//! Window-level layers: recovery banner, ⌘K palette (L6), route picker and the agent context menu (L5).

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyElement, ClickEvent, ClipboardItem, Context, Div, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, Rect};
use crate::session::{
    DesktopSession, DetailsSubView, ManagementView, PanelTab, PopoutSurface, RoutingTab, WindowKey,
};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::placed;

pub const PALETTE_W: f32 = 640.0;
pub const PALETTE_MAX_H: f32 = 480.0;
pub const ROUTE_PICKER_W: f32 = 532.0;
pub const ROUTE_PICKER_H: f32 = 590.0;
pub const MENU_W: f32 = 256.0;
pub const MENU_H: f32 = 378.0;

static RECOVERY_DRAWER_OPEN: AtomicBool = AtomicBool::new(false);

/// Palette rect: centered, 18% from the top, max height min(480, 60% of height).
pub fn palette_rect(layout: &LayoutRects) -> Rect {
    let window = layout.window;
    let h = PALETTE_MAX_H.min(window.h * 0.6);
    Rect::new(
        ((window.w - PALETTE_W) / 2.0).round(),
        (window.h * 0.18).round(),
        PALETTE_W,
        h,
    )
}

/// Route picker rect: anchored above the composer or centered when space is tight.
pub fn route_picker_rect(layout: &LayoutRects) -> Rect {
    let window = layout.window;
    let w = ROUTE_PICKER_W.min((window.w - 32.0).max(320.0));
    let h = ROUTE_PICKER_H.min((window.h - 96.0).max(280.0));
    let x = layout
        .composer
        .x
        .max(16.0)
        .min((window.w - w - 16.0).max(16.0));
    let y = (layout.composer.y - h - 8.0)
        .max(layout.chrome.bottom() + 12.0)
        .min((window.h - h - 16.0).max(12.0));
    Rect::new(x.round(), y.round(), w.round(), h.round())
}

/// Context menu rect at `position`, flipped to stay inside the window.
pub fn menu_rect(layout: &LayoutRects, position: (f32, f32), height: f32) -> Rect {
    let window = layout.window;
    let x = if position.0 + MENU_W > window.w {
        position.0 - MENU_W
    } else {
        position.0
    };
    let y = if position.1 + height > window.h {
        position.1 - height
    } else {
        position.1
    };
    Rect::new(x.max(0.0), y.max(0.0), MENU_W, height)
}

fn overlay_keycap(label: impl Into<SharedString>) -> Div {
    div()
        .font_family(theme::FONT_MONO)
        .text_size(px(theme::size::MONO_COUNTER))
        .font_weight(FontWeight::MEDIUM)
        .flex()
        .items_center()
        .justify_center()
        .h(px(20.0))
        .min_w(px(20.0))
        .px(px(5.0))
        .rounded(px(5.0))
        .bg(theme::LIP)
        .text_color(theme::BODY)
        .child(label.into())
}

fn top_highlight_seam() -> Div {
    div().w_full().h(px(1.0)).flex_none().bg(theme::HIGHLIGHT)
}

/// Draws whichever layers are open above every region; an empty element when none are.
pub fn render_overlays(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let mut layers = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    let mut any = false;

    if let Some(banner) = session
        .snapshot
        .recovery_banner()
        .filter(|b| b.unresolved_count > 0 && !session.recovery_banner_dismissed)
    {
        any = true;
        layers = layers.child(render_recovery_banner(session, layout, &banner, cx));
    }

    if session.command_palette_open {
        any = true;
        layers = layers
            .child(
                placed(layout.window)
                    .id("palette-scrim")
                    .bg(theme::BG.alpha(theme::SCRIM_ALPHA))
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_command_palette(cx))),
            )
            .child(render_command_palette(session, layout, cx));
    }

    if session.route_picker_open {
        any = true;
        layers = layers
            .child(
                placed(layout.window)
                    .id("route-picker-backdrop")
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.route_picker_open = false;
                        cx.notify();
                    })),
            )
            .child(render_route_picker(session, layout, cx));
    }

    if let Some(menu) = &session.context_menu {
        any = true;
        layers = layers
            .child(
                placed(layout.window)
                    .id("context-menu-backdrop")
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.context_menu = None;
                        cx.notify();
                    })),
            )
            .child(render_context_menu(session, layout, menu, cx));
    }

    if any {
        layers.into_any_element()
    } else {
        div().into_any_element()
    }
}

fn outcome_badge(status: Option<i32>) -> (&'static str, theme::Token, theme::Token) {
    match status.and_then(|s| v1::RecoveryOutcomeStatus::try_from(s).ok()) {
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeResumed) => (
            "RESUMED",
            theme::STATUS_POSITIVE,
            AgentState::Running.color(),
        ),
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeStillPaused) => (
            "STILL_PAUSED",
            theme::STATUS_WARN,
            AgentState::NeedsYou.color(),
        ),
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeFailedRetryable) => (
            "FAILED_RETRYABLE",
            theme::STATUS_RED,
            AgentState::Failed.color(),
        ),
        Some(v1::RecoveryOutcomeStatus::RecoveryOutcomeSkipped) => {
            ("SKIPPED", theme::RAISED, theme::MUTED)
        }
        None => ("PAUSED", theme::STATUS_WARN, theme::RECONNECT),
    }
}

fn render_recovery_banner(
    session: &DesktopSession,
    layout: &LayoutRects,
    banner: &akort_client::RecoveryBanner,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let outcomes: Vec<&v1::RecoveryLeadOutcome> = session
        .snapshot
        .recovery_outcomes
        .iter()
        .filter(|((rid, _), _)| rid == &banner.recovery_id)
        .map(|(_, o)| o)
        .collect();
    let drawer_open = RECOVERY_DRAWER_OPEN.load(Ordering::Relaxed) || !outcomes.is_empty();
    let banner_w = 560.0_f32.min((layout.window.w - 24.0).max(320.0));
    let x = (layout.window.w - banner_w - 16.0).max(8.0).round();
    let y = (layout.chrome.bottom() + 8.0).round();
    let headline = format!(
        "Connection restored · {} leads paused",
        banner.unresolved_count
    );

    let mut card = div()
        .flex()
        .flex_col()
        .w(px(banner_w))
        .rounded(px(8.0))
        .bg(theme::WARN)
        .border_1()
        .border_color(theme::RECONNECT.alpha(0.5))
        .shadow_lg()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(40.0))
                .px(px(12.0))
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .child(
                            components::text(
                                theme::size::CHROME + bump,
                                theme::RECONNECT,
                                theme::RECONNECTING.symbol,
                            )
                            .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            components::text(theme::size::CHROME + bump, theme::INK, headline)
                                .font_weight(FontWeight::MEDIUM)
                                .truncate(),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_none()
                        .gap(px(6.0))
                        .child(
                            components::secondary_button(
                                "recovery-toggle-drawer",
                                if drawer_open { "Hide" } else { "Details" },
                            )
                            .h(px(24.0))
                            .px(px(8.0))
                            .on_click(cx.listener(
                                |_, _: &ClickEvent, _, cx| {
                                    let prev = RECOVERY_DRAWER_OPEN.load(Ordering::Relaxed);
                                    RECOVERY_DRAWER_OPEN.store(!prev, Ordering::Relaxed);
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            components::secondary_button("recovery-resume-all", "Resume all")
                                .h(px(24.0))
                                .border_color(theme::RECONNECT)
                                .text_color(theme::RECONNECT)
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    RECOVERY_DRAWER_OPEN.store(true, Ordering::Relaxed);
                                    s.resume_all_recovery(cx);
                                })),
                        )
                        .child(
                            components::secondary_button("recovery-dismiss", "Dismiss")
                                .h(px(24.0))
                                .px(px(8.0))
                                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                                    s.dismiss_recovery_banner(cx);
                                })),
                        ),
                ),
        );

    if drawer_open {
        let mut rows: Vec<(String, Option<i32>, String)> = outcomes
            .iter()
            .map(|o| (o.lead_id.clone(), o.status, o.detail.clone()))
            .collect();
        for ((rid, lead_id), entry) in session.snapshot.recovery_leads.iter() {
            if rid == &banner.recovery_id
                && entry.unresolved
                && !rows.iter().any(|(id, _, _)| id == lead_id)
            {
                let status = entry.last_outcome.as_ref().and_then(|o| o.status);
                let detail = entry
                    .last_outcome
                    .as_ref()
                    .map(|o| o.detail.clone())
                    .unwrap_or_else(|| "Paused during disconnect".to_owned());
                rows.push((lead_id.clone(), status, detail));
            }
        }
        let mut drawer = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(theme::RECONNECT.alpha(0.25))
            .bg(theme::PANEL);
        if rows.is_empty() {
            drawer = drawer.child(components::text(
                theme::size::CHROME_SMALL + bump,
                theme::MUTED,
                format!(
                    "{} of {} paused leads awaiting resume.",
                    banner.unresolved_count, banner.total_leads
                ),
            ));
        } else {
            for (lead_id, status, detail) in rows.into_iter().take(6) {
                let (label, fill, color) = outcome_badge(status);
                let name = session
                    .agent(&lead_id)
                    .map_or_else(|| lead_id.clone(), |a| a.title.clone());
                drawer = drawer.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .h(px(24.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .min_w_0()
                                .child(
                                    components::mono(
                                        theme::size::MONO_COUNTER + bump,
                                        color,
                                        label,
                                    )
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(fill),
                                )
                                .child(
                                    components::text(
                                        theme::size::CHROME_SMALL + bump,
                                        theme::INK,
                                        name,
                                    )
                                    .truncate(),
                                ),
                        )
                        .child(
                            components::text(theme::size::TRAY_LABEL + bump, theme::MUTED, detail)
                                .truncate(),
                        ),
                );
            }
        }
        drawer = drawer.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .pt(px(4.0))
                .border_t_1()
                .border_color(theme::HAIRLINE)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::TERTIARY,
                    format!(
                        "batch {} · {} unresolved",
                        banner.recovery_id, banner.unresolved_count
                    ),
                ))
                .child(
                    components::secondary_button("recovery-retry-unresolved", "Retry unresolved")
                        .h(px(24.0))
                        .border_color(theme::RECONNECT)
                        .text_color(theme::RECONNECT)
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            s.resume_all_recovery(cx);
                        })),
                ),
        );
        card = card.child(drawer);
    }

    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .child(card)
        .into_any_element()
}

const SCOPE_CHIPS: [(&str, &str); 5] = [
    (">", "> Commands"),
    ("@", "@ Agents"),
    ("#", "# PRs"),
    ("/", "/ Missions"),
    ("~", "~ Harnesses"),
];

fn active_scope(query: &str) -> (Option<&'static str>, &str) {
    let trimmed = query.trim_start();
    for (prefix, _) in SCOPE_CHIPS {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return (Some(prefix), rest.trim_start());
        }
    }
    (None, trimmed)
}

fn render_command_palette(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let rect = palette_rect(layout);
    let (scope, needle) = active_scope(&session.command_palette_query);
    let needle_lower = needle.to_ascii_lowercase();
    let matches_query =
        |text: &str| needle_lower.is_empty() || text.to_ascii_lowercase().contains(&needle_lower);

    let active_agents: Vec<&v1::Agent> = session
        .snapshot
        .agents
        .values()
        .filter(|a| {
            matches!(
                DesktopSession::agent_state(a),
                Some(AgentState::Running | AgentState::Waiting | AgentState::NeedsYou)
            )
        })
        .collect();
    let running_count = session
        .active_mission()
        .and_then(|m| m.counts)
        .map_or(active_agents.len() as u64, |c| c.running);
    let mission_breadcrumb = session.active_mission().map_or_else(
        || "Atlas · Live courier tracking".to_owned(),
        |m| format!("Atlas · {}", m.title),
    );

    let search_bar = div()
        .w_full()
        .flex_none()
        .h(px(40.0))
        .px(px(10.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_2()
        .border_color(theme::FOCUS)
        .child(
            components::text(
                theme::size::HEADING + bump,
                if session.command_palette_query.is_empty() {
                    theme::MUTED
                } else {
                    theme::INK
                },
                if session.command_palette_query.is_empty() {
                    "Search missions, agents, PRs, commands…".to_owned()
                } else {
                    session.command_palette_query.clone()
                },
            )
            .truncate(),
        )
        .child(
            overlay_keycap("Esc")
                .id("palette-esc")
                .cursor_pointer()
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_command_palette(cx))),
        );

    let chips_row = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pt(px(8.0))
        .pb(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .children(SCOPE_CHIPS.into_iter().map(|(prefix, label)| {
                    let selected = scope == Some(prefix);
                    components::pill_chip(label, selected)
                        .id(SharedString::from(format!("palette-scope-{prefix}")))
                        .cursor_pointer()
                        .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                            if active_scope(&s.command_palette_query).0 == Some(prefix) {
                                s.command_palette_query.clear();
                            } else {
                                s.command_palette_query = format!("{prefix} ");
                            }
                            cx.notify();
                        }))
                })),
        )
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::TERTIARY,
            "Tab cycles scope",
        ));

    let mut list = div()
        .id("palette-results-scroll")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .py(px(4.0))
        .overflow_y_scroll();

    let mut highlighted = false;
    let mut visible_count: usize = 0;
    let mut take_highlight = || {
        if !highlighted {
            highlighted = true;
            true
        } else {
            false
        }
    };

    if scope.is_none() || scope == Some("/") {
        let mut recent_rows = Vec::new();
        for (id, mission) in session
            .snapshot
            .missions
            .iter()
            .take(if scope == Some("/") { 5 } else { 1 })
        {
            if matches_query(&mission.title) {
                recent_rows.push((id.clone(), mission.title.clone()));
            }
        }
        if !recent_rows.is_empty() {
            list = list.child(
                components::section_label(if scope == Some("/") {
                    "MISSIONS"
                } else {
                    "RECENT"
                })
                .px(px(8.0))
                .py(px(4.0)),
            );
            for (mission_id, title) in recent_rows {
                let is_active = take_highlight();
                visible_count += 1;
                list = list.child(
                    palette_row(
                        format!("palette-mission-{mission_id}"),
                        "◆",
                        theme::ACCENT,
                        title.clone(),
                        None,
                        "Mission",
                        format!("Atlas · {title}"),
                        is_active,
                        bump,
                    )
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.command_palette_open = false;
                        s.command_palette_query.clear();
                        s.select_mission(mission_id.clone(), cx);
                    })),
                );
            }
        }
    }

    if scope.is_none() || scope == Some("@") {
        let filtered: Vec<&v1::Agent> = active_agents
            .iter()
            .copied()
            .filter(|a| matches_query(&a.title) || matches_query(&a.role_key))
            .take(if scope == Some("@") { 5 } else { 2 })
            .collect();
        if !filtered.is_empty() {
            list = list.child(
                components::section_label(format!("ACTIVE AGENTS · {running_count}"))
                    .px(px(8.0))
                    .pt(px(6.0))
                    .pb(px(4.0)),
            );
            for agent in filtered {
                let id = agent
                    .r#ref
                    .as_ref()
                    .map_or_else(|| agent.title.clone(), |r| r.id.clone());
                let state = DesktopSession::agent_state(agent).unwrap_or(AgentState::Running);
                let is_active = take_highlight();
                visible_count += 1;
                let role_label = capitalize_role(&agent.role_key);
                let parent_crumb = agent
                    .parent_id
                    .as_deref()
                    .and_then(|pid| session.agent(pid))
                    .map(|p| format!("{} · {role_label}", p.title))
                    .unwrap_or_else(|| format!("{mission_breadcrumb} · {role_label}"));
                list = list.child(
                    palette_row(
                        format!("palette-agent-{id}"),
                        theme::role_symbol(&agent.role_key),
                        theme::BODY,
                        agent.title.clone(),
                        Some(state),
                        role_label,
                        parent_crumb,
                        is_active,
                        bump,
                    )
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.selected_agent_id = Some(id.clone());
                        s.active_management = None;
                        s.active_tab = PanelTab::Tree;
                        s.command_palette_open = false;
                        s.command_palette_query.clear();
                        cx.notify();
                    })),
                );
            }
            list = list.child(
                div()
                    .id("palette-show-all-agents")
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::HIGHLIGHT))
                    .child(components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::ACCENT,
                        format!("Show all {running_count} agents →"),
                    ))
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.active_management = None;
                        s.active_tab = PanelTab::Tree;
                        s.command_palette_open = false;
                        s.command_palette_query.clear();
                        cx.notify();
                    })),
            );
        }
    }

    if scope == Some("#") {
        list = list.child(components::section_label("PRS").px(px(8.0)).py(px(4.0)));
        for (id, pr) in session.snapshot.prs.iter().take(4) {
            let label = format!("#{} {}", pr.number, pr.branch);
            if !matches_query(&label) {
                continue;
            }
            let pr_id = id.clone();
            let is_active = take_highlight();
            visible_count += 1;
            list = list.child(
                palette_row(
                    format!("palette-pr-{id}"),
                    "#",
                    theme::ACCENT,
                    label,
                    None,
                    pr.head_sha.clone(),
                    format!("{} · Pull request", pr.repo_id),
                    is_active,
                    bump,
                )
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.selected_pr_id = pr_id.clone();
                    s.active_management = None;
                    s.active_tab = PanelTab::Prs;
                    s.command_palette_open = false;
                    s.command_palette_query.clear();
                    cx.notify();
                })),
            );
        }
    }

    if scope == Some("~") {
        list = list.child(
            components::section_label("HARNESSES")
                .px(px(8.0))
                .py(px(4.0)),
        );
        for (id, account) in session.snapshot.accounts.iter().take(4) {
            let label = format!("{} · {}", account.harness_key, account.label);
            if !matches_query(&label) {
                continue;
            }
            let is_active = take_highlight();
            visible_count += 1;
            let pins = session.snapshot.pins_on(id);
            list = list.child(
                palette_row(
                    format!("palette-harness-{id}"),
                    "~",
                    theme::MUTED,
                    label,
                    None,
                    format!("{pins} pins"),
                    "Routing & Accounts",
                    is_active,
                    bump,
                )
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.active_management = Some(ManagementView::Routing(RoutingTab::Registry));
                    s.command_palette_open = false;
                    s.command_palette_query.clear();
                    cx.notify();
                })),
            );
        }
    }

    if scope.is_none() || scope == Some(">") {
        let pause_label = if session.is_paused() {
            "Resume Tree"
        } else {
            "Pause Tree"
        };
        list = list.child(
            components::section_label("COMMANDS")
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(4.0)),
        );
        if matches_query(pause_label) {
            let is_active = take_highlight();
            visible_count += 1;
            list = list.child(
                palette_row(
                    "palette-cmd-pause-tree",
                    ">",
                    theme::MUTED,
                    pause_label,
                    None,
                    "Mission",
                    mission_breadcrumb.clone(),
                    is_active,
                    bump,
                )
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.command_palette_open = false;
                    s.command_palette_query.clear();
                    s.pause_or_resume_tree(cx);
                })),
            );
        }
        if matches_query("Open Route Picker") {
            let is_active = take_highlight();
            visible_count += 1;
            list = list.child(
                palette_row(
                    "palette-cmd-route-picker",
                    ">",
                    theme::MUTED,
                    "Open Route Picker",
                    None,
                    "Routing",
                    "Composer · Route override",
                    is_active,
                    bump,
                )
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.command_palette_open = false;
                    s.command_palette_query.clear();
                    s.route_picker_open = true;
                    cx.notify();
                })),
            );
        }
    }

    let footer = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(34.0))
        .px(px(12.0))
        .bg(theme::PALETTE)
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(footer_hint("↵", "Open", bump))
                .child(footer_hint("⌘↵", "Split", bump))
                .child(footer_hint("⌘K", "Actions", bump)),
        )
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            format!("{visible_count} shown · ↕ Scroll"),
        ));

    placed(rect)
        .child(
            components::l6_surface()
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .child(top_highlight_seam())
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .px(px(10.0))
                        .pt(px(10.0))
                        .overflow_hidden()
                        .child(search_bar)
                        .child(chips_row)
                        .child(components::hairline_h())
                        .child(list),
                )
                .child(footer),
        )
        .into_any_element()
}

fn capitalize_role(role: &str) -> String {
    let mut chars = role.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => "Agent".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn palette_row(
    id: impl Into<gpui::ElementId>,
    glyph: &'static str,
    glyph_color: theme::Token,
    title: impl Into<SharedString>,
    status: Option<AgentState>,
    metric: impl Into<SharedString>,
    breadcrumb: impl Into<SharedString>,
    active: bool,
    bump: f32,
) -> gpui::Stateful<Div> {
    let right = match status {
        Some(state) => components::status_badge(state).into_any_element(),
        None => components::mono(theme::size::MONO_COUNTER + bump, theme::MUTED, metric)
            .flex_none()
            .into_any_element(),
    };
    let mut row = div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .h(px(42.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::HIGHLIGHT))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(24.0))
                        .rounded(px(6.0))
                        .bg(theme::TILE)
                        .border_1()
                        .border_color(theme::CARD_EDGE)
                        .text_size(px(theme::size::CHROME + bump))
                        .text_color(glyph_color)
                        .child(glyph),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .child(components::title(theme::size::NODE_TITLE + bump, title).truncate())
                        .child(
                            components::metadata(theme::size::TRAY_LABEL + bump, breadcrumb)
                                .truncate(),
                        ),
                ),
        )
        .child(right);
    if active {
        row = row.bg(theme::HIGHLIGHT);
    }
    row
}

fn footer_hint(key: &'static str, label: &'static str, bump: f32) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(overlay_keycap(key))
        .child(components::text(
            theme::size::TRAY_LABEL + bump,
            theme::MUTED,
            label,
        ))
}

fn render_route_picker(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let rect = route_picker_rect(layout);
    let north_pins = session.snapshot.pins_on("codex-north");
    let studio_slots = session
        .snapshot
        .accounts
        .get("local-v1-studio")
        .and_then(|a| Some((a.slots_used?, a.slots_total?)))
        .map_or_else(
            || "3/4 slots".to_owned(),
            |(used, total)| format!("{used}/{total} slots"),
        );

    let search_bar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(36.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::INPUT_EDGE)
        .child(components::text(
            theme::size::CHROME + bump,
            theme::MUTED,
            "Search harnesses, models, pools…",
        ))
        .child(components::pill_chip("Provider: Any", false));

    let body = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .px(px(10.0))
        .py(px(8.0))
        .overflow_hidden()
        .child(
            components::section_label("FAVORITES")
                .px(px(8.0))
                .py(px(4.0)),
        )
        .child(route_row(
            "route-fav-gpt5-north",
            "GPT-5 · High · Atlas North 38%",
            format!("{north_pins} pins · Primary"),
            true,
            bump,
            cx,
        ))
        .child(route_row(
            "route-fav-claude-opus",
            "Claude Opus · Team",
            "Anthropic · Ready",
            false,
            bump,
            cx,
        ))
        .child(
            components::section_label("RECENT")
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(4.0)),
        )
        .child(route_row(
            "route-recent-gpt5-team",
            "GPT-5 · Medium · Atlas Team 62%",
            "Codex · Pool",
            false,
            bump,
            cx,
        ))
        .child(
            components::section_label("CODEX")
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(4.0)),
        )
        .child(route_row(
            "route-codex-north",
            "GPT-5 · High · Atlas North 38%",
            "38% used",
            false,
            bump,
            cx,
        ))
        .child(route_row(
            "route-codex-team",
            "GPT-5 · Medium · Atlas Team 62%",
            "62% used",
            false,
            bump,
            cx,
        ))
        .child(
            components::section_label("OTHER PROVIDERS")
                .px(px(8.0))
                .pt(px(6.0))
                .pb(px(4.0)),
        )
        .child(route_row(
            "route-other-claude-sonnet",
            "Claude Sonnet 4.5 · Team",
            "Anthropic",
            false,
            bump,
            cx,
        ))
        .child(route_row(
            "route-other-opencode-qwen3",
            "OpenCode Qwen3 Coder · Lab",
            "Lab box",
            false,
            bump,
            cx,
        ))
        .child(route_row(
            "route-other-local-qwen4",
            format!("Local /v1 · Qwen4-35B-A3B · Studio {studio_slots}"),
            "Local GPU",
            false,
            bump,
            cx,
        ));

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(34.0))
        .px(px(12.0))
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(footer_hint("↑↓", "Navigate", bump))
                .child(footer_hint("↵", "Use for new agents", bump))
                .child(footer_hint("⌘↵", "Pin to thread", bump)),
        )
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
                    s.route_picker_open = false;
                    s.active_management = Some(ManagementView::Routing(RoutingTab::Registry));
                    cx.notify();
                })),
        );

    placed(rect)
        .child(
            components::l5_surface()
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .child(top_highlight_seam())
                .child(div().px(px(10.0)).pt(px(10.0)).child(search_bar))
                .child(body)
                .child(footer),
        )
        .into_any_element()
}

fn route_row(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    active: bool,
    bump: f32,
    cx: &mut Context<DesktopSession>,
) -> gpui::Stateful<Div> {
    let mut row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(34.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::HIGHLIGHT))
        .child(
            components::text(theme::size::NODE_TITLE + bump, theme::INK, label)
                .font_weight(FontWeight::MEDIUM)
                .truncate(),
        )
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::MUTED,
            detail,
        ))
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
            s.route_picker_open = false;
            cx.notify();
        }));
    if active {
        row = row.bg(theme::HIGHLIGHT);
    }
    row
}

fn menu_item(
    id: impl Into<gpui::ElementId>,
    icon: &'static str,
    label: &'static str,
    shortcut: Option<&'static str>,
    danger: bool,
    focused: bool,
    bump: f32,
) -> gpui::Stateful<Div> {
    let text_color = if danger {
        theme::DANGER
    } else if focused {
        theme::INK
    } else {
        theme::BODY
    };
    let icon_color = if danger {
        theme::DANGER
    } else if focused {
        theme::INK
    } else {
        theme::MUTED
    };
    let mut row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(|s| s.bg(theme::HIGHLIGHT))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(14.0))
                        .font_family(theme::FONT_MONO)
                        .text_size(px(theme::size::CHROME_SMALL + bump))
                        .text_color(icon_color)
                        .child(icon),
                )
                .child(
                    components::text(theme::size::NODE_TITLE + bump, text_color, label)
                        .font_weight(FontWeight::MEDIUM),
                ),
        );
    if focused {
        row = row.bg(theme::RAISED);
    }
    if let Some(key) = shortcut {
        row = row.child(
            components::mono(theme::size::MONO_COUNTER + bump, theme::MUTED, key)
                .font_weight(FontWeight::MEDIUM),
        );
    }
    row
}

fn menu_divider() -> Div {
    div().py(px(4.0)).child(components::hairline_h())
}

fn render_context_menu(
    session: &DesktopSession,
    layout: &LayoutRects,
    menu: &crate::session::ContextMenuState,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let rect = menu_rect(layout, menu.position, MENU_H);
    let agent_id = menu.agent_id.clone();
    let mission_id = session.active_mission_id.clone();
    let thread_link = session.agent(&agent_id).map_or_else(
        || format!("akort://agent/{agent_id}"),
        |a| format!("akort://thread/{}", a.thread_id),
    );

    let id_open = agent_id.clone();
    let id_split = agent_id.clone();
    let id_popout = agent_id.clone();
    let id_pin = agent_id.clone();
    let id_followup = agent_id.clone();
    let id_steer = agent_id.clone();
    let id_subtree = agent_id.clone();
    let id_logs = agent_id.clone();
    let id_copy = agent_id.clone();
    let id_restart = agent_id.clone();
    let id_stop = agent_id.clone();

    placed(rect)
        .child(
            components::l5_surface()
                .rounded(px(8.0))
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .child(top_highlight_seam())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .p(px(6.0))
                        .child(
                            menu_item(
                                "ctx-open-panel",
                                "▸",
                                "Open in Panel",
                                Some("↵"),
                                false,
                                true,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.selected_agent_id = Some(id_open.clone());
                                    s.context_menu = None;
                                    s.set_tab(PanelTab::Tree, cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-open-split",
                                "‖",
                                "Open in split",
                                Some("⌘↵"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.selected_agent_id = Some(id_split.clone());
                                    if !s.pinned_grid_ids.contains(&id_split) {
                                        s.pinned_grid_ids.push(id_split.clone());
                                    }
                                    s.context_menu = None;
                                    s.set_tab(PanelTab::Grid, cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-pop-out",
                                "↗",
                                "Pop out window",
                                Some("⇧⌘O"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, window, cx| {
                                    s.context_menu = None;
                                    s.open_or_focus_popout(
                                        WindowKey {
                                            mission_id: mission_id.clone(),
                                            surface: PopoutSurface::Agent,
                                            target_id: id_popout.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-pin-grid",
                                "▪",
                                "Pin to Grid",
                                Some("⇧⌘G"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    if !s.pinned_grid_ids.contains(&id_pin) {
                                        s.pinned_grid_ids.push(id_pin.clone());
                                    }
                                    s.context_menu = None;
                                    s.set_tab(PanelTab::Grid, cx);
                                },
                            )),
                        )
                        .child(menu_divider())
                        .child(
                            menu_item(
                                "ctx-follow-up",
                                "→",
                                "Send follow-up",
                                Some("F"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.select_agent(Some(id_followup.clone()), cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-steer-now",
                                "»",
                                "Steer now",
                                Some("⇧↵"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.selected_agent_id = Some(id_steer.clone());
                                    s.context_menu = None;
                                    s.steer_now(cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-focus-subtree",
                                "◎",
                                "Focus subtree",
                                Some("Z"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.tree_focused_subtree = Some(id_subtree.clone());
                                    s.context_menu = None;
                                    s.set_tab(PanelTab::Tree, cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-view-logs",
                                "≡",
                                "View logs & details",
                                Some("D"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.selected_agent_id = Some(id_logs.clone());
                                    s.active_details = DetailsSubView::Log;
                                    s.context_menu = None;
                                    s.set_tab(PanelTab::Details, cx);
                                },
                            )),
                        )
                        .child(menu_divider())
                        .child(
                            menu_item(
                                "ctx-copy-link",
                                "⌘",
                                "Copy thread link",
                                Some("⇧⌘C"),
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        thread_link.clone(),
                                    ));
                                    s.context_menu = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-copy-id",
                                "#",
                                "Copy agent ID",
                                None,
                                false,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        id_copy.clone(),
                                    ));
                                    s.context_menu = None;
                                    cx.notify();
                                },
                            )),
                        )
                        .child(menu_divider())
                        .child(
                            menu_item(
                                "ctx-restart",
                                "↻",
                                "Restart (fresh context)",
                                None,
                                true,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.selected_agent_id = Some(id_restart.clone());
                                    s.composer_steer_native = false;
                                    s.context_menu = None;
                                    s.steer_now(cx);
                                },
                            )),
                        )
                        .child(
                            menu_item(
                                "ctx-stop-agent",
                                "■",
                                "Stop agent",
                                Some("⌘."),
                                true,
                                false,
                                bump,
                            )
                            .on_click(cx.listener(
                                move |s, _: &ClickEvent, _, cx| {
                                    s.context_menu = None;
                                    s.stop_agent(&id_stop, cx);
                                },
                            )),
                        ),
                ),
        )
        .into_any_element()
}
