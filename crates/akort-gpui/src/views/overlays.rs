//! Window-level layers: recovery banner, ⌘K palette (L6), route picker and the agent context menu (L5).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui::{
    AnyElement, ClickEvent, Context, Div, FocusHandle, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled,
    Window, WindowId, div, px,
};

use crate::components;
use crate::layout::{LayoutRects, Rect};
use crate::session::{
    AgentAction, DesktopSession, ManagementView, OperationalStopKind, PanelTab, RoutingTab,
    operational_stop_kind,
};
use crate::theme::{self, AgentState};
use crate::v1;
use crate::views::placed;

pub const PALETTE_W: f32 = 640.0;
pub const PALETTE_MAX_H: f32 = 480.0;
pub const ROUTE_PICKER_W: f32 = 532.0;
pub const ROUTE_PICKER_H: f32 = 590.0;
pub const MENU_W: f32 = 256.0;
pub const MENU_H: f32 = 276.0;

static RECOVERY_DRAWER_OPEN: AtomicBool = AtomicBool::new(false);
static PALETTE_SELECTED_INDEX: AtomicUsize = AtomicUsize::new(0);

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

/// Context menu rect at `position`, flipped and clamped to stay inside the window.
pub fn menu_rect(layout: &LayoutRects, position: (f32, f32), height: f32) -> Rect {
    let window = layout.window;
    let max_x = (window.w - MENU_W).max(0.0);
    let max_y = (window.h - height).max(0.0);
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
    Rect::new(x.clamp(0.0, max_x), y.clamp(0.0, max_y), MENU_W, height)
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

fn context_menu_visible_in_window(
    menu: &crate::session::ContextMenuState,
    window_id: Option<WindowId>,
    is_main_window: bool,
) -> bool {
    window_id.map_or(is_main_window, |id| menu.matches_window(id, is_main_window))
}

/// Draws whichever layers are open above every region; an empty element when none are.
pub fn render_overlays(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_overlays_for_window(session, layout, None, true, None, cx)
}

/// Draws open overlay layers, optionally binding `palette_focus` to the command palette search.
pub fn render_overlays_with_focus(
    session: &DesktopSession,
    layout: &LayoutRects,
    palette_focus: Option<&FocusHandle>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_overlays_for_window(session, layout, None, true, palette_focus, cx)
}

/// Draws open overlay layers scoped to one window so pop-outs never mirror main-window or sibling overlays.
pub fn render_overlays_for_window(
    session: &DesktopSession,
    layout: &LayoutRects,
    window_id: Option<WindowId>,
    is_main_window: bool,
    palette_focus: Option<&FocusHandle>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let mut layers = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    let mut any = false;

    if is_main_window {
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
                        .occlude()
                        .bg(theme::BG.alpha(theme::SCRIM_ALPHA))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
                            s.toggle_command_palette(cx);
                        })),
                )
                .child(render_command_palette(session, layout, palette_focus, cx));
        } else {
            PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
        }

        if session.route_picker_open {
            any = true;
            layers = layers
                .child(
                    placed(layout.window)
                        .id("route-picker-backdrop")
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            s.route_picker_open = false;
                            cx.notify();
                        })),
                )
                .child(render_route_picker(session, layout, cx));
        }
    }

    if let Some(menu) = &session.context_menu
        && context_menu_visible_in_window(menu, window_id, is_main_window)
    {
        any = true;
        layers = layers
            .child(
                placed(layout.window)
                    .id("context-menu-backdrop")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if s.context_menu.as_ref().is_some_and(|m| {
                            context_menu_visible_in_window(m, window_id, is_main_window)
                        }) {
                            s.context_menu = None;
                            cx.notify();
                        }
                    })),
            )
            .child(render_context_menu(
                session,
                layout,
                menu,
                window_id,
                is_main_window,
                cx,
            ));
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
                        .child(components::icon(
                            theme::RECONNECTING.glyph,
                            14.0,
                            theme::RECONNECT,
                        ))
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
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum PaletteAction {
    SelectMission(String),
    OpenAgentInline(String),
    OpenPr(String),
    OpenRoutingRegistry,
    TogglePauseTree,
    OpenRoutePicker,
}

struct PaletteEntry {
    id: String,
    icon: &'static str,
    icon_color: theme::Token,
    title: String,
    status: Option<AgentState>,
    metric: String,
    breadcrumb: String,
    action: PaletteAction,
}

fn move_palette_selection(delta: isize, len: usize) -> usize {
    if len == 0 {
        PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
        return 0;
    }
    let current = PALETTE_SELECTED_INDEX.load(Ordering::Relaxed).min(len - 1);
    let next = if delta < 0 {
        if current == 0 { len - 1 } else { current - 1 }
    } else {
        (current + 1) % len
    };
    PALETTE_SELECTED_INDEX.store(next, Ordering::Relaxed);
    next
}

fn cycle_palette_scope(query: &mut String, reverse: bool) {
    let (current, rest) = active_scope(query);
    let rest_owned = rest.to_owned();
    let idx = current.and_then(|p| SCOPE_CHIPS.iter().position(|(prefix, _)| *prefix == p));
    let next_scope = if reverse {
        match idx {
            None => Some(SCOPE_CHIPS[SCOPE_CHIPS.len() - 1].0),
            Some(0) => None,
            Some(i) => Some(SCOPE_CHIPS[i - 1].0),
        }
    } else {
        match idx {
            None => Some(SCOPE_CHIPS[0].0),
            Some(i) if i + 1 < SCOPE_CHIPS.len() => Some(SCOPE_CHIPS[i + 1].0),
            Some(_) => None,
        }
    };
    *query = match next_scope {
        Some(prefix) if rest_owned.is_empty() => format!("{prefix} "),
        Some(prefix) => format!("{prefix} {rest_owned}"),
        None => rest_owned,
    };
}

fn activate_palette_action(
    session: &mut DesktopSession,
    action: PaletteAction,
    cx: &mut Context<DesktopSession>,
) {
    session.command_palette_open = false;
    session.command_palette_query.clear();
    PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
    match action {
        PaletteAction::SelectMission(mission_id) => {
            session.select_mission(mission_id, cx);
        }
        PaletteAction::OpenAgentInline(agent_id) => {
            if let Some(target) = session.resolve_agent_target(&agent_id) {
                session.open_agent_inline(target, cx);
            } else {
                session.selected_agent_id = Some(agent_id);
                session.active_management = None;
                session.active_tab = PanelTab::Tree;
                cx.notify();
            }
        }
        PaletteAction::OpenPr(pr_id) => {
            session.selected_pr_id = pr_id;
            session.active_management = None;
            session.active_tab = PanelTab::Prs;
            cx.notify();
        }
        PaletteAction::OpenRoutingRegistry => {
            session.active_management = Some(ManagementView::Routing(RoutingTab::Registry));
            cx.notify();
        }
        PaletteAction::TogglePauseTree => {
            session.pause_or_resume_tree(cx);
        }
        PaletteAction::OpenRoutePicker => {
            session.route_picker_open = true;
            cx.notify();
        }
    }
}

fn render_command_palette(
    session: &DesktopSession,
    layout: &LayoutRects,
    palette_focus: Option<&FocusHandle>,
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

    let mut sections: Vec<(String, Vec<PaletteEntry>, bool)> = Vec::new();

    if scope.is_none() || scope == Some("/") {
        let mut mission_entries = Vec::new();
        for (id, mission) in session
            .snapshot
            .missions
            .iter()
            .take(if scope == Some("/") { 5 } else { 1 })
        {
            if matches_query(&mission.title) {
                mission_entries.push(PaletteEntry {
                    id: format!("palette-mission-{id}"),
                    icon: "layers",
                    icon_color: theme::ACCENT,
                    title: mission.title.clone(),
                    status: None,
                    metric: "Mission".to_owned(),
                    breadcrumb: format!("Atlas · {}", mission.title),
                    action: PaletteAction::SelectMission(id.clone()),
                });
            }
        }
        if !mission_entries.is_empty() {
            let label = if scope == Some("/") {
                "MISSIONS".to_owned()
            } else {
                "RECENT".to_owned()
            };
            sections.push((label, mission_entries, false));
        }
    }

    if scope.is_none() || scope == Some("@") {
        let mut agent_entries = Vec::new();
        for agent in active_agents
            .iter()
            .copied()
            .filter(|a| matches_query(&a.title) || matches_query(&a.role_key))
            .take(if scope == Some("@") { 5 } else { 2 })
        {
            let id = agent
                .r#ref
                .as_ref()
                .map_or_else(|| agent.title.clone(), |r| r.id.clone());
            let state = DesktopSession::agent_state(agent).unwrap_or(AgentState::Running);
            let role_label = capitalize_role(&agent.role_key);
            let parent_crumb = agent
                .parent_id
                .as_deref()
                .and_then(|pid| session.agent(pid))
                .map(|p| format!("{} · {role_label}", p.title))
                .unwrap_or_else(|| format!("{mission_breadcrumb} · {role_label}"));
            agent_entries.push(PaletteEntry {
                id: format!("palette-agent-{id}"),
                icon: theme::role_icon_name(&agent.role_key),
                icon_color: theme::BODY,
                title: agent.title.clone(),
                status: Some(state),
                metric: role_label,
                breadcrumb: parent_crumb,
                action: PaletteAction::OpenAgentInline(id),
            });
        }
        if !agent_entries.is_empty() {
            sections.push((
                format!("ACTIVE AGENTS · {running_count}"),
                agent_entries,
                true,
            ));
        }
    }

    if scope == Some("#") {
        let mut pr_entries = Vec::new();
        for (id, pr) in session.snapshot.prs.iter().take(4) {
            let label = format!("#{} {}", pr.number, pr.branch);
            if !matches_query(&label) {
                continue;
            }
            pr_entries.push(PaletteEntry {
                id: format!("palette-pr-{id}"),
                icon: "git-pull-request",
                icon_color: theme::ACCENT,
                title: label,
                status: None,
                metric: pr.head_sha.clone(),
                breadcrumb: format!("{} · Pull request", pr.repo_id),
                action: PaletteAction::OpenPr(id.clone()),
            });
        }
        sections.push(("PRS".to_owned(), pr_entries, false));
    }

    if scope == Some("~") {
        let mut harness_entries = Vec::new();
        for (id, account) in session.snapshot.accounts.iter().take(4) {
            let label = format!("{} · {}", account.harness_key, account.label);
            if !matches_query(&label) {
                continue;
            }
            let pins = session.snapshot.pins_on(id);
            harness_entries.push(PaletteEntry {
                id: format!("palette-harness-{id}"),
                icon: "cpu",
                icon_color: theme::MUTED,
                title: label,
                status: None,
                metric: format!("{pins} pins"),
                breadcrumb: "Routing & Accounts".to_owned(),
                action: PaletteAction::OpenRoutingRegistry,
            });
        }
        sections.push(("HARNESSES".to_owned(), harness_entries, false));
    }

    if scope.is_none() || scope == Some(">") {
        let pause_label = if session.is_paused() {
            "Resume Tree"
        } else {
            "Pause Tree"
        };
        let mut cmd_entries = Vec::new();
        if matches_query(pause_label) {
            cmd_entries.push(PaletteEntry {
                id: "palette-cmd-pause-tree".to_owned(),
                icon: if session.is_paused() { "play" } else { "pause" },
                icon_color: theme::MUTED,
                title: pause_label.to_owned(),
                status: None,
                metric: "Mission".to_owned(),
                breadcrumb: mission_breadcrumb.clone(),
                action: PaletteAction::TogglePauseTree,
            });
        }
        if matches_query("Open Route Picker") {
            cmd_entries.push(PaletteEntry {
                id: "palette-cmd-route-picker".to_owned(),
                icon: "sliders-horizontal",
                icon_color: theme::MUTED,
                title: "Open Route Picker".to_owned(),
                status: None,
                metric: "Routing".to_owned(),
                breadcrumb: "Composer · Route override".to_owned(),
                action: PaletteAction::OpenRoutePicker,
            });
        }
        sections.push(("COMMANDS".to_owned(), cmd_entries, false));
    }

    let key_actions: Vec<PaletteAction> = sections
        .iter()
        .flat_map(|(_, items, _)| items.iter().map(|entry| entry.action.clone()))
        .collect();
    let visible_count = key_actions.len();
    let selected_idx = if visible_count == 0 {
        0
    } else {
        PALETTE_SELECTED_INDEX
            .load(Ordering::Relaxed)
            .min(visible_count - 1)
    };
    PALETTE_SELECTED_INDEX.store(selected_idx, Ordering::Relaxed);

    let caret = div()
        .w(px(2.0))
        .h(px(16.0))
        .flex_none()
        .rounded(px(1.0))
        .bg(theme::FOCUS);
    let mut query_display = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .flex_1()
        .min_w_0();
    if session.command_palette_query.is_empty() {
        query_display = query_display.child(caret).child(
            components::text(
                theme::size::HEADING + bump,
                theme::MUTED,
                "Search missions, agents, PRs, commands…",
            )
            .truncate(),
        );
    } else {
        query_display = query_display
            .child(
                components::text(
                    theme::size::HEADING + bump,
                    theme::INK,
                    session.command_palette_query.clone(),
                )
                .truncate(),
            )
            .child(caret);
    }

    let mut search_bar = div()
        .id("palette-search-input")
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
        .cursor_text()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .flex_1()
                .min_w_0()
                .child(components::icon("search", 14.0, theme::MUTED))
                .child(query_display),
        )
        .child(
            overlay_keycap("Esc")
                .id("palette-esc")
                .cursor_pointer()
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
                    s.toggle_command_palette(cx);
                })),
        );
    if let Some(focus) = palette_focus.cloned() {
        search_bar = search_bar.on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
            window.focus(&focus, cx);
            cx.notify();
        }));
    }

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
                            PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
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

    let mut flat_idx = 0usize;
    for (section_idx, (label, entries, show_all_agents)) in sections.into_iter().enumerate() {
        let mut header = components::section_label(label).px(px(8.0)).pb(px(4.0));
        header = if section_idx == 0 {
            header.pt(px(4.0))
        } else {
            header.pt(px(6.0))
        };
        list = list.child(header);
        for entry in entries {
            let is_active = flat_idx == selected_idx;
            flat_idx += 1;
            let action = entry.action;
            list = list.child(
                palette_row(
                    entry.id,
                    entry.icon,
                    entry.icon_color,
                    entry.title,
                    entry.status,
                    entry.metric,
                    entry.breadcrumb,
                    is_active,
                    bump,
                )
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    activate_palette_action(s, action.clone(), cx);
                })),
            );
        }
        if show_all_agents {
            list = list.child(
                div()
                    .id("palette-show-all-agents")
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::HIGHLIGHT))
                    .child(components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::ACCENT,
                        format!("Show all {running_count} agents"),
                    ))
                    .child(components::icon("arrow-right", 12.0, theme::ACCENT))
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.active_management = None;
                        s.active_tab = PanelTab::Tree;
                        s.command_palette_open = false;
                        s.command_palette_query.clear();
                        PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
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
                .child(footer_hint("↑↓", "Navigate", bump))
                .child(footer_hint("↵", "Open", bump))
                .child(footer_hint("Esc", "Close", bump)),
        )
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::TERTIARY,
            format!("{visible_count} shown"),
        ));

    let mut surface = components::l6_surface()
        .key_context("PaletteSearch")
        .flex()
        .flex_col()
        .size_full()
        .overflow_hidden();
    if let Some(focus) = palette_focus {
        surface = surface.track_focus(focus);
    }
    surface = surface
        .on_key_down(cx.listener(move |s, event: &KeyDownEvent, _, cx| {
            let ks = &event.keystroke;
            if ks.key == "escape" || ks.modifiers.control || ks.modifiers.platform {
                return;
            }
            match ks.key.as_str() {
                "up" => {
                    move_palette_selection(-1, key_actions.len());
                    cx.stop_propagation();
                    cx.notify();
                }
                "down" => {
                    move_palette_selection(1, key_actions.len());
                    cx.stop_propagation();
                    cx.notify();
                }
                "enter" => {
                    if !key_actions.is_empty() {
                        let idx = PALETTE_SELECTED_INDEX
                            .load(Ordering::Relaxed)
                            .min(key_actions.len() - 1);
                        let action = key_actions[idx].clone();
                        activate_palette_action(s, action, cx);
                    }
                    cx.stop_propagation();
                }
                "backspace" => {
                    s.command_palette_query.pop();
                    PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
                    cx.stop_propagation();
                    cx.notify();
                }
                "tab" => {
                    cycle_palette_scope(&mut s.command_palette_query, ks.modifiers.shift);
                    PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if !ks.modifiers.alt
                        && let Some(ch) = ks.key_char.as_deref()
                        && !ch.is_empty()
                        && !ch.chars().any(char::is_control)
                    {
                        s.command_palette_query.push_str(ch);
                        PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
                        cx.stop_propagation();
                        cx.notify();
                    }
                }
            }
        }))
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
        .child(footer);

    // Keep occlusion on the outer positioned wrapper so `surface`'s `track_focus` mouse-down still runs first.
    placed(rect)
        .id("command-palette-card")
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(surface)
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
    icon_name: &'static str,
    icon_color: theme::Token,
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
                        .child(components::icon(icon_name, 14.0, icon_color)),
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
        .gap(px(8.0))
        .h(px(36.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::INPUT_EDGE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .min_w_0()
                .child(components::icon("search", 14.0, theme::MUTED))
                .child(components::text(
                    theme::size::CHROME + bump,
                    theme::MUTED,
                    "Search harnesses, models, pools…",
                )),
        )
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
        .id("route-picker-card")
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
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

fn step_context_menu_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let clamped = current.min(len - 1);
    if delta < 0 {
        if clamped == 0 { len - 1 } else { clamped - 1 }
    } else {
        (clamped + 1) % len
    }
}

/// Handles Up/Down/Enter for an open main-window context menu; returns `false` for all other keys.
pub fn handle_context_menu_key(
    session: &mut DesktopSession,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) -> bool {
    handle_context_menu_key_for_window(session, event, true, window, cx)
}

/// Handles Up/Down/Enter only when the open context menu belongs to `window`.
pub fn handle_context_menu_key_for_window(
    session: &mut DesktopSession,
    event: &KeyDownEvent,
    is_main_window: bool,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) -> bool {
    if !session
        .context_menu
        .as_ref()
        .is_some_and(|m| m.matches_window(window.window_handle().window_id(), is_main_window))
    {
        return false;
    }
    let ks = &event.keystroke;
    if ks.modifiers.control || ks.modifiers.platform || ks.modifiers.alt {
        return false;
    }
    let count = AgentAction::ALL.len();
    match ks.key.as_str() {
        "up" => {
            if let Some(menu) = &mut session.context_menu {
                menu.selected_index = step_context_menu_index(menu.selected_index, -1, count);
            }
            cx.notify();
            true
        }
        "down" => {
            if let Some(menu) = &mut session.context_menu {
                menu.selected_index = step_context_menu_index(menu.selected_index, 1, count);
            }
            cx.notify();
            true
        }
        "enter" => {
            let Some(menu) = session.context_menu.take() else {
                return false;
            };
            let selected = menu.selected_index.min(count - 1);
            let action = AgentAction::ALL[selected];
            let target = menu
                .target
                .or_else(|| session.resolve_agent_target(&menu.agent_id));
            if let Some(target) = target {
                session.dispatch_agent_action(target, action, window, cx);
            } else {
                cx.notify();
            }
            true
        }
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextMenuItemSpec {
    action: AgentAction,
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    shortcut: Option<&'static str>,
    destructive: bool,
}

fn context_menu_specs(
    is_pinned: bool,
    can_pin: bool,
    stop_kind: OperationalStopKind,
    watcher_paused: bool,
    selected_index: usize,
) -> Vec<ContextMenuItemSpec> {
    let selected = selected_index.min(AgentAction::ALL.len() - 1);
    AgentAction::ALL
        .into_iter()
        .enumerate()
        .map(|(idx, action)| {
            let (id, icon, label, destructive) = match action {
                AgentAction::OpenInline => {
                    ("ctx-open-inline", "message-square", action.label(), false)
                }
                AgentAction::PopOutWindow => {
                    ("ctx-pop-out", "external-link", action.label(), false)
                }
                AgentAction::PinToGrid => (
                    "ctx-pin-grid",
                    "pin",
                    if is_pinned {
                        "Unpin from Grid"
                    } else {
                        action.label()
                    },
                    false,
                ),
                AgentAction::SteerNow => ("ctx-steer-now", "zap", action.label(), false),
                AgentAction::FocusSubtree => ("ctx-focus-subtree", "focus", action.label(), false),
                AgentAction::ViewDetailsAndLogs => ("ctx-view-logs", "logs", action.label(), false),
                AgentAction::CopyThreadLink => ("ctx-copy-link", "link", action.label(), false),
                AgentAction::RestartFresh => ("ctx-restart", "rotate-ccw", action.label(), true),
                AgentAction::StopAgentOrSubtree => {
                    let (icon, label, destructive) = match stop_kind {
                        OperationalStopKind::Watcher if watcher_paused => {
                            ("play", "Resume watcher", false)
                        }
                        OperationalStopKind::Watcher => ("pause", "Pause watcher", true),
                        OperationalStopKind::Subtree => ("square", "Stop subtree", true),
                        OperationalStopKind::SingleAgent => ("square", "Stop agent", true),
                    };
                    ("ctx-stop-agent", icon, label, destructive)
                }
            };
            let shortcut = if action == AgentAction::PinToGrid && !is_pinned && !can_pin {
                Some("4/4")
            } else if idx == selected {
                Some("↵")
            } else {
                None
            };
            ContextMenuItemSpec {
                action,
                id,
                icon,
                label,
                shortcut,
                destructive,
            }
        })
        .collect()
}

fn menu_item(spec: &ContextMenuItemSpec, focused: bool, bump: f32) -> gpui::Stateful<Div> {
    let text_color = if spec.destructive {
        theme::DANGER
    } else if focused {
        theme::INK
    } else {
        theme::BODY
    };
    let icon_color = if spec.destructive {
        theme::DANGER
    } else if focused {
        theme::INK
    } else {
        theme::MUTED
    };
    let hover_bg = if spec.destructive {
        theme::STATUS_RED.alpha(0.65)
    } else {
        theme::HIGHLIGHT.hsla()
    };
    let mut row = div()
        .id(spec.id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(components::icon(spec.icon, 14.0, icon_color))
                .child(
                    components::text(theme::size::NODE_TITLE + bump, text_color, spec.label)
                        .font_weight(FontWeight::MEDIUM),
                ),
        );
    if focused {
        row = row.bg(if spec.destructive {
            theme::STATUS_RED.alpha(0.65)
        } else {
            theme::RAISED.hsla()
        });
    }
    if let Some(key) = spec.shortcut {
        row = row.child(
            components::mono(
                theme::size::MONO_COUNTER + bump,
                if spec.destructive {
                    theme::DANGER
                } else {
                    theme::MUTED
                },
                key,
            )
            .font_weight(FontWeight::MEDIUM),
        );
    }
    row
}

fn menu_divider() -> Div {
    div().py(px(4.0)).child(
        div()
            .w_full()
            .h(px(1.0))
            .flex_none()
            .bg(theme::hairline_rgba()),
    )
}

fn render_context_menu(
    session: &DesktopSession,
    layout: &LayoutRects,
    menu: &crate::session::ContextMenuState,
    window_id: Option<WindowId>,
    is_main_window: bool,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let rect = menu_rect(layout, menu.position, MENU_H);
    let target_agent_id = menu
        .target
        .as_ref()
        .map_or(menu.agent_id.as_str(), |t| t.agent_id.as_str());
    let is_pinned = session.is_pinned_to_grid(target_agent_id);
    let can_pin = session.can_pin_to_grid();
    let stop_kind = operational_stop_kind(session.agent(target_agent_id));
    let watcher_paused = session.is_watcher_agent_paused(target_agent_id);
    let selected_index = menu.selected_index.min(AgentAction::ALL.len() - 1);
    let specs = context_menu_specs(
        is_pinned,
        can_pin,
        stop_kind,
        watcher_paused,
        selected_index,
    );

    let mut content = div().flex().flex_col().p(px(6.0));
    let mut emitted_destructive_divider = false;

    for (idx, spec) in specs.iter().enumerate() {
        if spec.action.is_destructive() && !emitted_destructive_divider {
            emitted_destructive_divider = true;
            content = content.child(menu_divider());
        }
        let action = spec.action;
        let menu_target = menu.target.clone();
        let agent_id = menu.agent_id.clone();
        content = content.child(
            menu_item(spec, idx == selected_index, bump)
                .on_hover(cx.listener(move |s, is_hovered: &bool, _, cx| {
                    if *is_hovered
                        && let Some(menu) = &mut s.context_menu
                        && context_menu_visible_in_window(menu, window_id, is_main_window)
                        && menu.selected_index != idx
                    {
                        menu.selected_index = idx;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let target = menu_target
                        .clone()
                        .or_else(|| s.resolve_agent_target(&agent_id));
                    if s.context_menu.as_ref().is_some_and(|m| {
                        context_menu_visible_in_window(m, window_id, is_main_window)
                    }) {
                        s.context_menu = None;
                    }
                    if let Some(target) = target {
                        s.dispatch_agent_action(target, action, window, cx);
                    } else {
                        cx.notify();
                    }
                })),
        );
    }

    placed(rect)
        .id("context-menu-card")
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            components::l5_surface()
                .rounded(px(8.0))
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .child(top_highlight_seam())
                .child(content),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use akort_client::shadow::atlas::{AGENT_MAP_VIEW, AGENT_PR_WATCH, ENV_LOCAL};
    use akort_client::{AkortStore, BackendMode, DeviceScope, connect};
    use gpui::{
        AppContext as _, AssetSource, Keystroke, Modifiers, TestAppContext, VisualContext as _,
        point, size,
    };

    use super::*;
    use crate::RootView;
    use crate::layout::compute_layout;
    use crate::perf::layout_tree;
    use crate::session::{DensityMode, bootstrap_store, is_watcher_paused};
    use crate::views::shortcuts::register_keybindings;
    use crate::views::tree::{TreeViewState, build_topology, effective_camera, metrics_for_layout};

    const UNBOUND_SHORTCUTS: [&str; 7] = ["⇧⌘O", "⇧⌘G", "⇧↵", "Z", "D", "⇧⌘C", "⌘."];

    fn key_down(stroke: &'static str) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: Keystroke::parse(stroke).expect("valid keystroke"),
            is_held: false,
            prefer_character_input: false,
        }
    }

    fn open_test_session(
        cx: &mut TestAppContext,
    ) -> (gpui::Entity<DesktopSession>, gpui::VisualTestContext) {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
        let (store, shadow, mission_id) = rt.block_on(async {
            let connected = connect(BackendMode::Shadow).await.expect("shadow connects");
            let scope = DeviceScope {
                environment_id: ENV_LOCAL.to_owned(),
                principal_id: "owner-test".to_owned(),
                device_id: "device-overlays-test".to_owned(),
            };
            let store = AkortStore::new(connected.client.clone(), scope);
            let mission_id = bootstrap_store(&store).await.expect("store bootstraps");
            (store, connected.shadow, mission_id)
        });
        cx.update(register_keybindings);
        let session = cx.new(|cx| {
            DesktopSession::new(
                rt,
                store,
                shadow,
                "shadow",
                mission_id,
                DensityMode::Dense,
                cx,
            )
        });
        let (_root, vcx) =
            cx.add_window_view(|window, cx| RootView::new(session.clone(), window, cx));
        let vcx = vcx.clone();
        vcx.simulate_resize(size(px(1440.0), px(900.0)));
        vcx.run_until_parked();
        (session, vcx)
    }

    #[test]
    fn context_menu_exposes_exact_nine_actions_with_zero_unbound_shortcuts() {
        let specs = context_menu_specs(false, true, OperationalStopKind::SingleAgent, false, 0);
        assert_eq!(specs.len(), 9);
        let actions: Vec<AgentAction> = specs.iter().map(|s| s.action).collect();
        assert_eq!(actions, AgentAction::ALL);

        assert!(specs[..7].iter().all(|s| !s.destructive));
        assert!(specs[7..].iter().all(|s| s.destructive));
        assert_eq!(specs[0].label, "Open inline");
        assert_eq!(specs[0].shortcut, Some("↵"));
        assert!(specs[1..].iter().all(|s| s.shortcut.is_none()));
        assert_eq!(specs[2].label, "Pin to Grid");
        assert_eq!(specs[7].label, "Restart (fresh context)");
        assert_eq!(specs[8].label, "Stop agent");
        assert_eq!(specs[8].icon, "square");

        for selected in 0..AgentAction::ALL.len() {
            for is_pinned in [false, true] {
                for can_pin in [false, true] {
                    for stop_kind in [
                        OperationalStopKind::Watcher,
                        OperationalStopKind::Subtree,
                        OperationalStopKind::SingleAgent,
                    ] {
                        for paused in [false, true] {
                            let rows =
                                context_menu_specs(is_pinned, can_pin, stop_kind, paused, selected);
                            for (idx, row) in rows.iter().enumerate() {
                                if let Some(shortcut) = row.shortcut {
                                    assert!(
                                        !UNBOUND_SHORTCUTS.contains(&shortcut),
                                        "unbound shortcut `{shortcut}` advertised on row {idx}"
                                    );
                                    assert!(
                                        shortcut == "↵" || shortcut == "4/4",
                                        "unexpected shortcut badge `{shortcut}` on row {idx}"
                                    );
                                }
                            }
                            let pin_full = !is_pinned && !can_pin && selected == 2;
                            if !pin_full {
                                assert_eq!(rows[selected].shortcut, Some("↵"));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn context_menu_adapts_pin_state_and_reversible_watcher_labels() {
        let active_watcher_agent = v1::Agent {
            role_key: "watcher".to_owned(),
            state: Some(v1::AgentState::Waiting as i32),
            ..Default::default()
        };
        let paused_watcher_agent = v1::Agent {
            role_key: "watcher".to_owned(),
            state: Some(v1::AgentState::Stopped as i32),
            ..Default::default()
        };
        let queued_watcher_agent = v1::Agent {
            role_key: "watcher".to_owned(),
            state: Some(v1::AgentState::Queued as i32),
            ..Default::default()
        };

        let active = context_menu_specs(
            true,
            false,
            operational_stop_kind(Some(&active_watcher_agent)),
            is_watcher_paused(&active_watcher_agent),
            0,
        );
        assert_eq!(active[2].label, "Unpin from Grid");
        assert_eq!(active[2].shortcut, None);
        assert_eq!(active[8].label, "Pause watcher");
        assert_eq!(active[8].icon, "pause");
        assert!(active[8].destructive);

        for agent in [&paused_watcher_agent, &queued_watcher_agent] {
            let paused = context_menu_specs(
                false,
                true,
                operational_stop_kind(Some(agent)),
                is_watcher_paused(agent),
                8,
            );
            assert_eq!(paused[8].label, "Resume watcher");
            assert_eq!(paused[8].icon, "play");
            assert!(!paused[8].destructive);
            assert_eq!(paused[8].shortcut, Some("↵"));
        }

        let lead_at_limit =
            context_menu_specs(false, false, OperationalStopKind::Subtree, false, 0);
        assert_eq!(lead_at_limit[2].label, "Pin to Grid");
        assert_eq!(lead_at_limit[2].shortcut, Some("4/4"));
        assert_eq!(lead_at_limit[8].label, "Stop subtree");
        assert_eq!(lead_at_limit[8].icon, "square");
        assert!(lead_at_limit[8].destructive);
    }

    #[test]
    fn context_menu_index_stepping_wraps_cleanly() {
        assert_eq!(step_context_menu_index(0, -1, 9), 8);
        assert_eq!(step_context_menu_index(8, 1, 9), 0);
        assert_eq!(step_context_menu_index(3, 1, 9), 4);
        assert_eq!(step_context_menu_index(3, -1, 9), 2);
        assert_eq!(step_context_menu_index(99, 1, 9), 0);
        assert_eq!(step_context_menu_index(99, -1, 9), 7);
    }

    #[gpui::test]
    fn handle_context_menu_key_wraps_ignores_other_keys_and_executes_enter(
        cx: &mut TestAppContext,
    ) {
        let (session, mut vcx) = open_test_session(cx);

        let handled_closed = vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key(s, &key_down("down"), window, cx)
            })
        });
        assert!(!handled_closed);

        session.update(&mut vcx, |s, cx| {
            s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (500.0, 300.0), cx);
        });
        vcx.run_until_parked();

        assert_eq!(
            session.read_with(&vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(0)
        );

        let up_handled = vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key(s, &key_down("up"), window, cx)
            })
        });
        assert!(up_handled);
        assert_eq!(
            session.read_with(&vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(8)
        );

        let down_handled = vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key(s, &key_down("down"), window, cx)
            })
        });
        assert!(down_handled);
        assert_eq!(
            session.read_with(&vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(0)
        );

        for ignored in ["escape", "ctrl-k", "a"] {
            let handled = vcx.update(|window, cx| {
                session.update(cx, |s, cx| {
                    handle_context_menu_key(s, &key_down(ignored), window, cx)
                })
            });
            assert!(!handled, "key `{ignored}` must fall through to root");
        }
        assert!(session.read_with(&vcx, |s, _| s.context_menu.is_some()));

        for _ in 0..6 {
            vcx.update(|window, cx| {
                session.update(cx, |s, cx| {
                    assert!(handle_context_menu_key(s, &key_down("down"), window, cx));
                })
            });
        }
        assert_eq!(
            session.read_with(&vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(6)
        );

        let enter_handled = vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key(s, &key_down("enter"), window, cx)
            })
        });
        assert!(enter_handled);
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert!(s.context_menu.is_none());
            assert_eq!(s.status_notice.as_deref(), Some("Copied thread link"));
        });
    }

    #[gpui::test]
    fn overlay_backdrops_and_cards_occlude_mouse_down_over_tree_cards(cx: &mut TestAppContext) {
        let (session, mut vcx) = open_test_session(cx);

        let (pr_watch_center, scrim_card_center, picker_backdrop_card_center) =
            session.read_with(&vcx, |s, _| {
                let layout = compute_layout(
                    1440.0,
                    900.0,
                    s.density,
                    s.sidebar_collapsed,
                    s.active_tab,
                    false,
                );
                let root_id = s
                    .active_mission()
                    .map(|m| m.root_id.clone())
                    .unwrap_or_default();
                let metrics = metrics_for_layout(&layout, s.density);
                let topo = build_topology(
                    &s.snapshot.agents,
                    &root_id,
                    None,
                    false,
                    None,
                    layout.mode,
                    s.density,
                );
                let tree_layout = layout_tree(&topo.nodes, metrics);
                let camera = effective_camera(
                    &TreeViewState::default(),
                    &layout,
                    s.density,
                    tree_layout.world,
                );
                let card_center = |id: &str| {
                    let card = tree_layout.card(id).expect("tree card visible");
                    let (sx, sy) = camera.world_to_screen((card.rect.x, card.rect.y));
                    (
                        layout.panel_body.x + sx + (card.rect.w * camera.zoom) * 0.5,
                        layout.panel_body.y + sy + (card.rect.h * camera.zoom) * 0.5,
                    )
                };
                let pal_rect = palette_rect(&layout);
                let rp_rect = route_picker_rect(&layout);
                let contains = |r: Rect, p: (f32, f32)| {
                    p.0 >= r.x && p.0 <= r.right() && p.1 >= r.y && p.1 <= r.bottom()
                };
                let pr_watch = card_center(AGENT_PR_WATCH);
                let scrim_card = tree_layout
                    .cards
                    .iter()
                    .map(|c| card_center(&c.id))
                    .find(|&p| !contains(pal_rect, p))
                    .expect("tree card behind palette scrim");
                let picker_card = tree_layout
                    .cards
                    .iter()
                    .map(|c| card_center(&c.id))
                    .find(|&p| !contains(rp_rect, p))
                    .expect("tree card behind route picker backdrop");
                (pr_watch, scrim_card, picker_card)
            });

        // 1. Clicking context-menu-backdrop over PR watch dismisses menu without opening PR watch.
        session.update(&mut vcx, |s, cx| {
            s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (24.0, 60.0), cx);
        });
        vcx.run_until_parked();
        vcx.simulate_click(
            point(px(pr_watch_center.0), px(pr_watch_center.1)),
            Modifiers::default(),
        );
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert!(
                s.context_menu.is_none(),
                "backdrop click must dismiss context menu"
            );
            assert!(
                s.inline_agent.is_none(),
                "backdrop click must not leak into PR watch card"
            );
            assert_ne!(s.selected_agent_id.as_deref(), Some(AGENT_PR_WATCH));
        });

        // 2. Clicking a menu item positioned directly over PR watch runs only the menu action.
        let copy_row_y_offset = 1.0 + 6.0 + 6.0 * 28.0 + 14.0;
        let menu_anchor = (
            (pr_watch_center.0 - 40.0).max(0.0),
            (pr_watch_center.1 - copy_row_y_offset).max(0.0),
        );
        session.update(&mut vcx, |s, cx| {
            s.open_context_menu(AGENT_MAP_VIEW.to_owned(), menu_anchor, cx);
        });
        vcx.run_until_parked();
        vcx.simulate_click(
            point(px(pr_watch_center.0), px(pr_watch_center.1)),
            Modifiers::default(),
        );
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert!(s.context_menu.is_none());
            assert_eq!(s.status_notice.as_deref(), Some("Copied thread link"));
            assert!(
                s.inline_agent.is_none(),
                "menu item click must not leak to underlying PR watch"
            );
            assert_ne!(s.selected_agent_id.as_deref(), Some(AGENT_PR_WATCH));
        });

        // 3. Right-clicking context-menu-backdrop over PR watch does not open PR watch's menu.
        session.update(&mut vcx, |s, cx| {
            s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (24.0, 60.0), cx);
        });
        vcx.run_until_parked();
        vcx.simulate_mouse_down(
            point(px(pr_watch_center.0), px(pr_watch_center.1)),
            MouseButton::Right,
            Modifiers::default(),
        );
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert_eq!(
                s.context_menu.as_ref().map(|m| m.agent_id.as_str()),
                Some(AGENT_MAP_VIEW)
            );
        });
        session.update(&mut vcx, |s, cx| {
            s.context_menu = None;
            cx.notify();
        });
        vcx.run_until_parked();

        // 4. Clicking palette-scrim over an underlying Tree card closes palette without leaking.
        session.update(&mut vcx, |s, cx| {
            s.command_palette_open = true;
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.simulate_click(
            point(px(scrim_card_center.0), px(scrim_card_center.1)),
            Modifiers::default(),
        );
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert!(!s.command_palette_open);
            assert!(s.inline_agent.is_none());
        });

        // 5. Clicking route-picker-backdrop over a Tree card closes picker without leaking.
        session.update(&mut vcx, |s, cx| {
            s.route_picker_open = true;
            cx.notify();
        });
        vcx.run_until_parked();
        vcx.simulate_click(
            point(
                px(picker_backdrop_card_center.0),
                px(picker_backdrop_card_center.1),
            ),
            Modifiers::default(),
        );
        vcx.run_until_parked();
        session.read_with(&vcx, |s, _| {
            assert!(!s.route_picker_open);
            assert!(s.inline_agent.is_none());
        });
    }

    #[test]
    fn context_menu_bounds_flip_and_clamp_inside_viewport() {
        let layout = compute_layout(
            1440.0,
            900.0,
            DensityMode::Dense,
            false,
            PanelTab::Tree,
            false,
        );
        let normal = menu_rect(&layout, (400.0, 200.0), MENU_H);
        assert_eq!(normal, Rect::new(400.0, 200.0, MENU_W, MENU_H));

        let flipped = menu_rect(&layout, (1400.0, 860.0), MENU_H);
        assert_eq!(
            flipped,
            Rect::new(1400.0 - MENU_W, 860.0 - MENU_H, MENU_W, MENU_H)
        );
        assert!(flipped.right() <= layout.window.w);
        assert!(flipped.bottom() <= layout.window.h);

        let overflow = menu_rect(&layout, (1900.0, 1400.0), MENU_H);
        assert!(overflow.x >= 0.0 && overflow.right() <= layout.window.w);
        assert!(overflow.y >= 0.0 && overflow.bottom() <= layout.window.h);

        let negative = menu_rect(&layout, (-50.0, -30.0), MENU_H);
        assert_eq!(negative.x, 0.0);
        assert_eq!(negative.y, 0.0);
    }

    #[test]
    fn overlay_lucide_icons_exist_in_bundled_assets() {
        let assets = crate::AkortAssets;
        let mut icons = vec![
            "search",
            "layers",
            "arrow-right",
            "git-pull-request",
            "cpu",
            "play",
            "pause",
            "sliders-horizontal",
            theme::RECONNECTING.glyph,
        ];
        for stop_kind in [
            OperationalStopKind::Watcher,
            OperationalStopKind::Subtree,
            OperationalStopKind::SingleAgent,
        ] {
            for paused in [false, true] {
                for spec in context_menu_specs(false, true, stop_kind, paused, 0) {
                    icons.push(spec.icon);
                }
            }
        }
        for name in icons {
            let path = components::icon_path(name);
            assert!(
                assets.load(&path).unwrap().is_some(),
                "missing bundled overlay icon: {path}"
            );
        }
    }

    #[test]
    fn palette_selection_and_scope_cycling_behave_predictably() {
        PALETTE_SELECTED_INDEX.store(0, Ordering::Relaxed);
        assert_eq!(move_palette_selection(1, 3), 1);
        assert_eq!(move_palette_selection(1, 3), 2);
        assert_eq!(move_palette_selection(1, 3), 0);
        assert_eq!(move_palette_selection(-1, 3), 2);
        assert_eq!(move_palette_selection(1, 0), 0);

        let mut query = "map".to_owned();
        cycle_palette_scope(&mut query, false);
        assert_eq!(query, "> map");
        cycle_palette_scope(&mut query, false);
        assert_eq!(query, "@ map");
        cycle_palette_scope(&mut query, true);
        assert_eq!(query, "> map");
        cycle_palette_scope(&mut query, true);
        assert_eq!(query, "map");
    }

    #[gpui::test]
    fn window_scoped_context_menu_keys_and_palette_index_are_isolated_per_window(
        cx: &mut TestAppContext,
    ) {
        use crate::session::WindowKey;
        use crate::views::popout::PopoutView;

        let (session, mut main_vcx) = open_test_session(cx);
        let main_win_id = main_vcx.window_handle().window_id();
        let mission_id = session.read_with(&main_vcx, |s, _| s.active_mission_id.clone());
        let (_popout, popout_vcx) = cx.add_window_view(|window, cx| {
            PopoutView::new(session.clone(), WindowKey::tree(mission_id), window, cx)
        });
        let mut popout_vcx = popout_vcx.clone();
        let popout_win_id = popout_vcx.window_handle().window_id();
        assert_ne!(main_win_id, popout_win_id);

        // Main-window palette selection must not be reset when a pop-out renders overlays.
        session.update(&mut main_vcx, |s, cx| {
            s.command_palette_open = true;
            cx.notify();
        });
        PALETTE_SELECTED_INDEX.store(2, Ordering::Relaxed);
        popout_vcx.run_until_parked();
        assert_eq!(PALETTE_SELECTED_INDEX.load(Ordering::Relaxed), 2);
        session.update(&mut main_vcx, |s, cx| {
            s.command_palette_open = false;
            cx.notify();
        });

        // Unscoped (None) menu belongs to main window only.
        session.update(&mut main_vcx, |s, cx| {
            s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (300.0, 200.0), cx);
        });
        let popout_handled_unscoped = popout_vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key_for_window(s, &key_down("down"), false, window, cx)
            })
        });
        assert!(!popout_handled_unscoped);
        assert_eq!(
            session.read_with(&main_vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(0)
        );
        let main_handled_unscoped = main_vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key_for_window(s, &key_down("down"), true, window, cx)
            })
        });
        assert!(main_handled_unscoped);
        assert_eq!(
            session.read_with(&main_vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(1)
        );

        // Pop-out-scoped menu belongs to that pop-out only; main window ignores its keys.
        session.update(&mut popout_vcx, |s, cx| {
            s.open_context_menu_in_window(
                AGENT_PR_WATCH.to_owned(),
                (260.0, 220.0),
                Some(popout_win_id),
                cx,
            );
        });
        let main_handled_popout_menu = main_vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key_for_window(s, &key_down("down"), true, window, cx)
            })
        });
        assert!(!main_handled_popout_menu);
        assert_eq!(
            session.read_with(&popout_vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(0)
        );
        let popout_handled_own_menu = popout_vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_context_menu_key_for_window(s, &key_down("up"), false, window, cx)
            })
        });
        assert!(popout_handled_own_menu);
        assert_eq!(
            session.read_with(&popout_vcx, |s, _| s
                .context_menu
                .as_ref()
                .map(|m| m.selected_index)),
            Some(8)
        );
    }
}
