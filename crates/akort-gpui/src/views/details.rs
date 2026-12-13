//! Details: Resources, Ownership, Contracts, Stages, Watcher and Log, one section at a time.

use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Global, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, PANEL_TOOLBAR_H};
use crate::session::{DesktopSession, DetailsSubView, PanelTab};
use crate::theme::{self, AgentState};

const SUB_VIEWS: [(DetailsSubView, &str); 6] = [
    (DetailsSubView::Resources, "Resources"),
    (DetailsSubView::Ownership, "Ownership"),
    (DetailsSubView::Contracts, "Contracts"),
    (DetailsSubView::Stages, "Stages"),
    (DetailsSubView::Watcher, "Watcher"),
    (DetailsSubView::Log, "Log"),
];

struct DetailsUiState {
    gpu_acquired: bool,
    compile_released: bool,
    files_granted: bool,
    handup_acknowledged: bool,
    watcher_paused: bool,
    watcher_kill_requested: bool,
    log_find_open: bool,
    log_follow: bool,
    log_killed: bool,
}

impl Default for DetailsUiState {
    fn default() -> Self {
        Self {
            gpu_acquired: false,
            compile_released: false,
            files_granted: false,
            handup_acknowledged: false,
            watcher_paused: false,
            watcher_kill_requested: false,
            log_find_open: false,
            log_follow: true,
            log_killed: false,
        }
    }
}

impl Global for DetailsUiState {}

/// Fills `layout.panel` (36px switcher toolbar + active Details sub-view).
pub fn render_details(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let active = session.active_details;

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
                .gap(px(4.0))
                .children(SUB_VIEWS.into_iter().map(|(sub, label)| {
                    components::pill_chip(label, active == sub)
                        .id(SharedString::from(format!("details-tab-{label}")))
                        .cursor_pointer()
                        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                            s.active_details = sub;
                            cx.notify();
                        }))
                })),
        )
        .child(
            components::secondary_button("details-close", "Close")
                .h(px(28.0))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.set_tab(PanelTab::Tree, cx);
                })),
        );

    let body = match active {
        DetailsSubView::Resources => render_resources(bump, cx),
        DetailsSubView::Ownership => render_ownership(bump, cx),
        DetailsSubView::Contracts => render_contracts(session, bump, cx),
        DetailsSubView::Stages => render_stages(bump, cx),
        DetailsSubView::Watcher => render_watcher(bump, cx),
        DetailsSubView::Log => render_log(bump, cx),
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

fn card() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
}

fn badge(
    label: impl Into<SharedString>,
    fill: theme::Token,
    text: theme::Token,
    bump: f32,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .h(px(20.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .bg(fill)
        .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
        .text_color(text)
        .child(label.into())
}

fn render_resources(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (gpu_acquired, compile_released) = cx
        .try_global::<DetailsUiState>()
        .map(|s| (s.gpu_acquired, s.compile_released))
        .unwrap_or_default();

    let metrics = [
        ("CPU", "41%", 0.41_f32, AgentState::Running.color()),
        ("Memory", "68%", 0.68_f32, AgentState::Waiting.color()),
        ("Swap", "2%", 0.02_f32, theme::MUTED),
        ("North left", "62%", 0.62_f32, AgentState::Running.color()),
    ];

    let telemetry = div()
        .flex()
        .flex_row()
        .gap(px(10.0))
        .children(metrics.into_iter().map(|(label, value, frac, fill)| {
            div()
                .flex_1()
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
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            label,
                        ))
                        .child(
                            components::mono(theme::size::CHROME + bump, theme::INK, value)
                                .font_weight(FontWeight::SEMIBOLD),
                        ),
                )
                .child(components::progress_bar(frac, fill))
        }));

    let owned_resources = card()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("OWNED RESOURCES"))
                .child(badge(
                    "Wedged",
                    theme::STATUS_RED,
                    AgentState::Failed.color(),
                    bump,
                )),
        )
        .child(owned_row(
            "cargo test -p delivery",
            "Map view · pid 4411 · This Mac",
            "Running · 06:43",
            theme::STATUS_POSITIVE,
            AgentState::Running.color(),
            bump,
        ))
        .child(components::hairline_h())
        .child(owned_row(
            "cargo build -p events",
            "Events · pid 4420 · This Mac",
            "Wedged · 12:08",
            theme::STATUS_RED,
            AgentState::Failed.color(),
            bump,
        ));

    let compile_status = if compile_released {
        ("compile · 0/2", "Released", "Available", false)
    } else {
        (
            "compile · 2/2",
            "held 06:12",
            "Map view, Events · 2 waiting",
            true,
        )
    };
    let gpu_status = if gpu_acquired {
        ("gpu · 1/1", "held 00:01", "Replay tests · Studio", true)
    } else {
        ("gpu · 0/1", "Available", "Studio GPU slot", false)
    };

    let leases = card()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("ACTIVE RUNTIME LEASES"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            components::danger_button(
                                "details-force-release",
                                if compile_released {
                                    "Restore lease"
                                } else {
                                    "Force release"
                                },
                            )
                            .h(px(26.0))
                            .on_click(cx.listener(
                                |_, _: &ClickEvent, _, cx| {
                                    let ui = cx.default_global::<DetailsUiState>();
                                    ui.compile_released = !ui.compile_released;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            components::primary_button(
                                "details-acquire-lease",
                                if gpu_acquired {
                                    "Release gpu"
                                } else {
                                    "Acquire lease"
                                },
                            )
                            .h(px(26.0))
                            .on_click(cx.listener(
                                |_, _: &ClickEvent, _, cx| {
                                    let ui = cx.default_global::<DetailsUiState>();
                                    ui.gpu_acquired = !ui.gpu_acquired;
                                    cx.notify();
                                },
                            )),
                        ),
                ),
        )
        .child(lease_row(
            compile_status.0,
            compile_status.1,
            compile_status.2,
            compile_status.3,
            bump,
        ))
        .child(components::hairline_h())
        .child(lease_row(
            "cargo-build · 1/1",
            "held 12:08",
            "Map view · This Mac",
            true,
            bump,
        ))
        .child(components::hairline_h())
        .child(lease_row(
            gpu_status.0,
            gpu_status.1,
            gpu_status.2,
            gpu_status.3,
            bump,
        ));

    div()
        .id("details-resources-scroll")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .overflow_y_scroll()
        .child(telemetry)
        .child(owned_resources)
        .child(leases)
        .into_any_element()
}

fn owned_row(
    cmd: &str,
    meta: &str,
    state_label: &str,
    fill: theme::Token,
    text: theme::Token,
    bump: f32,
) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(components::mono(
                    theme::size::CHROME + bump,
                    theme::INK,
                    cmd.to_owned(),
                ))
                .child(components::text(
                    theme::size::TRAY_LABEL + bump,
                    theme::MUTED,
                    meta.to_owned(),
                )),
        )
        .child(badge(state_label.to_owned(), fill, text, bump))
}

fn lease_row(name: &str, held: &str, holders: &str, busy: bool, bump: f32) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            components::mono(
                                theme::size::CHROME + bump,
                                theme::INK,
                                name.to_owned(),
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::TERTIARY,
                            held.to_owned(),
                        )),
                )
                .child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::MUTED,
                    holders.to_owned(),
                )),
        )
        .child(if busy {
            badge(
                "In use",
                theme::STATUS_WARN,
                AgentState::NeedsYou.color(),
                bump,
            )
        } else {
            badge(
                "Available",
                theme::STATUS_POSITIVE,
                AgentState::Running.color(),
                bump,
            )
        })
}

fn render_ownership(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let granted = cx
        .try_global::<DetailsUiState>()
        .is_some_and(|s| s.files_granted);

    let rows = [
        (
            "src/location/stream.rs",
            "Location stream",
            "atlas-api",
            !granted,
        ),
        ("src/map/courier_layer.tsx", "Map view", "atlas-app", false),
        ("src/events/position.rs", "Events", "atlas-api", false),
        (
            "tests/replay/offline.rs",
            "Replay tests",
            "atlas-app",
            false,
        ),
    ];

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .pb(px(4.0))
        .border_b_1()
        .border_color(theme::LINE)
        .child(div().flex_1().child(components::section_label("FILE")))
        .child(div().w(px(130.0)).child(components::section_label("OWNER")))
        .child(
            div()
                .w(px(100.0))
                .child(components::section_label("REPOSITORY")),
        )
        .child(div().w(px(96.0)).child(components::section_label("LOCK")));

    let mut table = card()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("FILE OWNERSHIP"))
                .child(
                    components::primary_button(
                        "details-grant-files",
                        if granted { "Granted" } else { "Grant files" },
                    )
                    .h(px(26.0))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        let ui = cx.default_global::<DetailsUiState>();
                        ui.files_granted = !ui.files_granted;
                        cx.notify();
                    })),
                ),
        )
        .child(header);

    for (path, owner, repo, contested) in rows {
        table = table.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .py(px(6.0))
                .px(px(6.0))
                .rounded(px(6.0))
                .bg(if contested {
                    theme::STATUS_WARN
                } else {
                    theme::PANEL
                })
                .child(
                    div().flex_1().min_w(px(0.0)).child(
                        components::mono(
                            theme::size::CHROME_SMALL + bump,
                            theme::INK,
                            path.to_owned(),
                        )
                        .truncate(),
                    ),
                )
                .child(div().w(px(130.0)).child(components::text(
                    theme::size::CHROME_SMALL + bump,
                    theme::BODY,
                    owner,
                )))
                .child(div().w(px(100.0)).child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    repo,
                )))
                .child(div().w(px(96.0)).child(if contested {
                    badge(
                        "Contested",
                        theme::STATUS_RED,
                        AgentState::Failed.color(),
                        bump,
                    )
                } else {
                    badge(
                        "Exclusive",
                        theme::STATUS_BLUE,
                        AgentState::Waiting.color(),
                        bump,
                    )
                })),
        );
    }

    let worktrees = card()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::section_label("UMBRELLA WORKTREES"))
                .child(components::text(
                    theme::size::TRAY_LABEL + bump,
                    theme::TERTIARY,
                    "Auto-clean on merge",
                )),
        )
        .child(worktree_row(
            "atlas-app",
            "main → feat/live-map #248",
            "Auto-clean on merge",
            bump,
        ))
        .child(components::hairline_h())
        .child(worktree_row(
            "atlas-api",
            "main → feat/stream #193",
            "Auto-clean on merge",
            bump,
        ));

    div()
        .id("details-ownership-scroll")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .overflow_y_scroll()
        .child(table)
        .child(worktrees)
        .into_any_element()
}

fn worktree_row(repo: &str, branch: &str, policy: &str, bump: f32) -> gpui::Div {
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
                .child(
                    components::mono(theme::size::CHROME + bump, theme::INK, repo.to_owned())
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(components::mono(
                    theme::size::CHROME_SMALL + bump,
                    theme::MUTED,
                    branch.to_owned(),
                )),
        )
        .child(badge(policy.to_owned(), theme::RAISED, theme::MUTED, bump))
}

fn render_contracts(
    session: &DesktopSession,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let contracts = [
        (
            "C1 Position",
            "PositionEvent { courier_id, lat, lng, ts }",
            "Verified",
            true,
        ),
        (
            "C2 StreamFrame",
            "Monotonic sequence & heartbeat envelope",
            "Verified",
            true,
        ),
        (
            "C3 FallbackMarker",
            "Offline last-known pin contract",
            "In review",
            false,
        ),
        (
            "C4 ReplayCase",
            "Deterministic 8-case route fixture",
            "Verified",
            true,
        ),
        (
            "C5 ExportDay",
            "Local-day boundary invariant",
            "Pending",
            false,
        ),
        (
            "C6 bind_feed",
            "Client map subscription hook",
            "Verified",
            true,
        ),
    ];

    let artifacts = [
        ("replay.json · 8 cases", "48 KB · head b21a4dc"),
        ("offline-route.mp4 · 00:42", "3.4 MB · Map view"),
        ("ios-replay.log · 148 lines", "14 KB · iOS tests"),
    ];

    let mut scroll = div()
        .id("details-contracts-scroll")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .overflow_y_scroll();

    if session.is_paused() {
        scroll = scroll.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(theme::STATUS_WARN)
                .border_1()
                .border_color(AgentState::NeedsYou.color())
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(badge(
                            "Paused",
                            theme::PANEL,
                            AgentState::NeedsYou.color(),
                            bump,
                        ))
                        .child(
                            components::text(
                                theme::size::CHROME + bump,
                                theme::INK,
                                "Paused · 6 checkpoints saved",
                            )
                            .font_weight(FontWeight::MEDIUM),
                        ),
                )
                .child(
                    components::primary_button("details-resume-tree", "Resume Tree")
                        .h(px(28.0))
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.pause_or_resume_tree(cx);
                        })),
                ),
        );
    }

    let mut contracts_card = card().child(components::section_label("CONTRACTS · C1–C6"));
    for (index, (name, summary, status, verified)) in contracts.into_iter().enumerate() {
        if index > 0 {
            contracts_card = contracts_card.child(components::hairline_h());
        }
        contracts_card = contracts_card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            components::mono(
                                theme::size::CHROME + bump,
                                theme::INK,
                                name.to_owned(),
                            )
                            .font_weight(FontWeight::MEDIUM),
                        )
                        .child(components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::MUTED,
                            summary,
                        )),
                )
                .child(if verified {
                    badge(
                        status,
                        theme::STATUS_POSITIVE,
                        AgentState::Running.color(),
                        bump,
                    )
                } else {
                    badge(
                        status,
                        theme::STATUS_WARN,
                        AgentState::NeedsYou.color(),
                        bump,
                    )
                }),
        );
    }

    let mut artifacts_card = card().child(components::section_label("ARTIFACTS"));
    for (index, (name, meta)) in artifacts.into_iter().enumerate() {
        if index > 0 {
            artifacts_card = artifacts_card.child(components::hairline_h());
        }
        artifacts_card = artifacts_card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::mono(
                    theme::size::CHROME + bump,
                    theme::INK,
                    name.to_owned(),
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    meta.to_owned(),
                )),
        );
    }

    let verification_note = card()
        .child(components::section_label("VERIFICATION NOTE"))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            "All verified contracts match exact head b21a4dc. C3 FallbackMarker and C5 ExportDay remain gated until review and replay checks complete.",
        ));

    scroll
        .child(contracts_card)
        .child(artifacts_card)
        .child(verification_note)
        .into_any_element()
}

fn render_stages(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let acked = cx
        .try_global::<DetailsUiState>()
        .is_some_and(|s| s.handup_acknowledged);

    let stages = [
        ("Research", true, false),
        ("Spec", true, false),
        ("Build", false, true),
        ("Review", false, false),
        ("Verify", false, false),
        ("Ship", false, false),
    ];

    let track = card()
        .child(components::section_label("FEATURE STAGES"))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .children(
                    stages
                        .into_iter()
                        .enumerate()
                        .map(|(i, (name, done, current))| {
                            let chip = div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(if current {
                                    theme::TINT
                                } else if done {
                                    theme::STATUS_POSITIVE
                                } else {
                                    theme::TILE
                                })
                                .border_1()
                                .border_color(if current {
                                    theme::PRIMARY
                                } else {
                                    theme::CARD_EDGE
                                })
                                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                                .text_color(if current {
                                    theme::INK
                                } else if done {
                                    AgentState::Running.color()
                                } else {
                                    theme::MUTED
                                })
                                .child(if done {
                                    format!("✓ {name}")
                                } else {
                                    name.to_owned()
                                });
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(chip)
                                .when(i < 5, |el| {
                                    el.child(components::text(
                                        theme::size::CHROME_SMALL + bump,
                                        theme::TERTIARY,
                                        "→",
                                    ))
                                })
                        }),
                ),
        );

    let checks = [
        ("PositionEvent schema frozen", true),
        ("Map view courier interpolation", true),
        ("Replay fixtures seeded (8 cases)", true),
        ("Stream reconnect backoff verified", true),
        ("Refresh cadence confirmed by owner", false),
        ("Offline fallback marker gate", false),
    ];

    let mut checklist = card().child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(components::section_label("BUILD CHECKLIST"))
            .child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::MUTED,
                "4 / 6 satisfied",
            )),
    );
    for (title, ok) in checks {
        checklist = checklist.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(components::mono(
                    theme::size::CHROME + bump,
                    if ok {
                        AgentState::Running.color()
                    } else {
                        theme::TERTIARY
                    },
                    if ok { "✓" } else { "○" },
                ))
                .child(components::text(
                    theme::size::CHROME + bump,
                    if ok { theme::BODY } else { theme::MUTED },
                    title,
                )),
        );
    }

    let todos = [
        (
            "Merge Wave 03 results",
            "In progress",
            AgentState::Running.color(),
        ),
        (
            "Confirm refresh interval",
            "Blocked",
            AgentState::NeedsYou.color(),
        ),
        ("Ship mobile bundle", "Pending", theme::MUTED),
    ];

    let mut root_todos = card().child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(components::section_label("ROOT TODOS"))
            .child(
                components::primary_button(
                    "details-ack-handup",
                    if acked {
                        "Hand-up acknowledged"
                    } else {
                        "Acknowledge hand-up"
                    },
                )
                .h(px(26.0))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    let ui = cx.default_global::<DetailsUiState>();
                    ui.handup_acknowledged = !ui.handup_acknowledged;
                    cx.notify();
                })),
            ),
    );
    for (index, (title, state, color)) in todos.into_iter().enumerate() {
        if index > 0 {
            root_todos = root_todos.child(components::hairline_h());
        }
        root_todos = root_todos.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::INK,
                    title,
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    color,
                    state,
                )),
        );
    }

    div()
        .id("details-stages-scroll")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .overflow_y_scroll()
        .child(track)
        .child(checklist)
        .child(root_todos)
        .into_any_element()
}

fn render_watcher(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (paused, kill_requested) = cx
        .try_global::<DetailsUiState>()
        .map(|s| (s.watcher_paused, s.watcher_kill_requested))
        .unwrap_or_default();

    let cadence = card()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(components::section_label("PR WATCH · EVERY 30M"))
                        .child(components::status_badge(if paused {
                            AgentState::Stopped
                        } else {
                            AgentState::Waiting
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            components::secondary_button(
                                "watcher-toggle-pause",
                                if paused { "Resume" } else { "Pause" },
                            )
                            .h(px(26.0))
                            .on_click(cx.listener(
                                |_, _: &ClickEvent, _, cx| {
                                    let ui = cx.default_global::<DetailsUiState>();
                                    ui.watcher_paused = !ui.watcher_paused;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            components::danger_button(
                                "watcher-ask-root-kill",
                                if kill_requested {
                                    "Kill requested"
                                } else {
                                    "Ask Root to kill"
                                },
                            )
                            .h(px(26.0))
                            .on_click(cx.listener(
                                |_, _: &ClickEvent, _, cx| {
                                    let ui = cx.default_global::<DetailsUiState>();
                                    ui.watcher_kill_requested = !ui.watcher_kill_requested;
                                    cx.notify();
                                },
                            )),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(cadence_step("Observe", "Poll PRs #248, #193, #251", bump))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::TERTIARY,
                    "→",
                ))
                .child(cadence_step(
                    "Compare",
                    "Diff check status & head SHA",
                    bump,
                ))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::TERTIARY,
                    "→",
                ))
                .child(cadence_step("Notify", "Wake Root on failure only", bump)),
        );

    let triggers = card()
        .child(components::section_label("TRIGGERS"))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            "• Failing CI check on tracked PRs (#248, #193, #251)",
        ))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            "• Review verdict change or head SHA drift",
        ))
        .child(components::text(
            theme::size::CHROME + bump,
            theme::BODY,
            "• Merge conflict introduced on main",
        ));

    let runs = [
        ("10:30", "Quiet", "2s", true),
        ("10:00", "Quiet", "2s", true),
        ("09:30", "Notified", "3s", false),
        ("09:00", "Quiet", "2s", true),
    ];

    let mut last_runs = card().child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(components::section_label("LAST RUNS"))
            .child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::MUTED,
                "4 of 26",
            )),
    );
    for (index, (time, outcome, dur, quiet)) in runs.into_iter().enumerate() {
        if index > 0 {
            last_runs = last_runs.child(components::hairline_h());
        }
        last_runs = last_runs.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(components::mono(
                    theme::size::CHROME_SMALL + bump,
                    theme::INK,
                    time,
                ))
                .child(badge(
                    outcome,
                    if quiet {
                        theme::RAISED
                    } else {
                        theme::STATUS_WARN
                    },
                    if quiet {
                        theme::MUTED
                    } else {
                        AgentState::NeedsYou.color()
                    },
                    bump,
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    dur,
                )),
        );
    }

    div()
        .id("details-watcher-scroll")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(14.0))
        .overflow_y_scroll()
        .child(cadence)
        .child(triggers)
        .child(last_runs)
        .into_any_element()
}

fn cadence_step(title: &str, subtitle: &str, bump: f32) -> gpui::Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .bg(theme::TILE)
        .border_1()
        .border_color(theme::LINE)
        .child(
            components::text(theme::size::CHROME + bump, theme::INK, title.to_owned())
                .font_weight(FontWeight::MEDIUM),
        )
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::MUTED,
            subtitle.to_owned(),
        ))
}

fn render_log(bump: f32, cx: &mut Context<DesktopSession>) -> AnyElement {
    let (find_open, follow, killed) = cx
        .try_global::<DetailsUiState>()
        .map(|s| (s.log_find_open, s.log_follow, s.log_killed))
        .unwrap_or((false, true, false));

    let lines = [
        "10:40:01  $ cargo test -p delivery -- --nocapture",
        "10:40:03  Compiling atlas-events v0.4.2 (/workspace/atlas-api)",
        "10:40:08  Compiling delivery v0.4.2 (/workspace/atlas-api)",
        "10:40:14  Finished `test` profile [unoptimized + debuginfo] target(s) in 12.84s",
        "10:40:14  Running unittests src/lib.rs (target/debug/deps/delivery-9f1c2e0)",
        "10:40:15  test position::tests::monotonic_sequence ... ok",
        "10:40:15  test position::tests::clamps_jitter_under_2px ... ok",
        "10:40:16  test replay::tests::replay_keeps_marker ... ok",
        "10:40:17  test stream::tests::reconnect_preserves_cursor ... ok",
        "10:40:18  running 4 remaining offline replay cases against head b21a4dc...",
    ];

    let header = div()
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
                    components::mono(
                        theme::size::CHROME + bump,
                        theme::INK,
                        "cargo test -p delivery",
                    )
                    .font_weight(FontWeight::MEDIUM),
                )
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "pid 4411 · read-only",
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    components::secondary_button("log-find", "Find")
                        .h(px(26.0))
                        .border_color(if find_open {
                            theme::PRIMARY
                        } else {
                            theme::CARD_EDGE
                        })
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            let ui = cx.default_global::<DetailsUiState>();
                            ui.log_find_open = !ui.log_find_open;
                            cx.notify();
                        })),
                )
                .child(
                    components::pill_chip("Follow output", follow)
                        .id("log-follow")
                        .cursor_pointer()
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            let ui = cx.default_global::<DetailsUiState>();
                            ui.log_follow = !ui.log_follow;
                            cx.notify();
                        })),
                )
                .child(
                    components::danger_button(
                        "log-kill-command",
                        if killed { "Killed" } else { "Kill command" },
                    )
                    .h(px(26.0))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        let ui = cx.default_global::<DetailsUiState>();
                        ui.log_killed = true;
                        cx.notify();
                    })),
                ),
        );

    let mut container = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(14.0))
        .overflow_hidden()
        .child(header);

    if find_open {
        container = container.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::INPUT_EDGE)
                .child(components::mono(
                    theme::size::MONO_LOG + bump,
                    theme::MUTED,
                    "Find in output: replay_keeps_marker",
                ))
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    "1 match",
                )),
        );
    }

    let mut log_surface = div()
        .id("details-log-output")
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(theme::BG)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_y_scroll()
        .font_family(theme::FONT_MONO)
        .text_size(theme::type_px(theme::size::MONO_LOG, bump))
        .line_height(px(theme::size::MONO_LOG_LINE + bump))
        .text_color(theme::BODY)
        .children(lines.into_iter().map(|line| {
            let color = if line.contains("... ok") {
                AgentState::Running.color()
            } else if line.contains("$ ") {
                theme::INK
            } else {
                theme::BODY
            };
            div().text_color(color).child(line)
        }));

    if killed {
        log_surface = log_surface.child(
            div()
                .text_color(theme::DANGER)
                .child("10:40:19  [signal] SIGTERM sent to pid 4411"),
        );
    }

    container
        .child(log_surface)
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::TERTIARY,
            "Read-only output log · Closing logs leaves execution intact",
        ))
        .into_any_element()
}

trait FluentWhen: Sized {
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl<E> FluentWhen for E {}
