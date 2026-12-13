//! Main window: unified 40px chrome, collapsible rail, Coordinator, Control Panel, and 34px status strip.

use akort_client::shadow::atlas::{
    ENV_LOCAL, MISSION_IMPORT, MISSION_LIVE, MISSION_SEARCH, MISSION_USAGE, PROJECT_ATLAS,
    PROJECT_BEACON,
};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};

use crate::brand;
use crate::components;
use crate::layout::{LayoutMode, LayoutRects, Rect, compute_layout};
use crate::session::{
    DensityMode, DesktopSession, DetailsSubView, EnvTab, ManagementView, OnboardingStep, PanelTab,
    PopoutSurface, RoutingTab, WindowKey,
};
use crate::theme::{self, AgentState};
use crate::views::coordinator::{CoordinatorUiState, render_coordinator_with_state};
use crate::views::{
    details, environments, grid, local, needs_you, onboarding, overlays, placed, plan, prs,
    routing, tree,
};

#[derive(Debug, Default)]
struct ShellUiState {
    pause_menu_open: bool,
    stop_all_armed: bool,
    density_menu_open: bool,
}

impl ShellUiState {
    fn close_menus(&mut self) -> bool {
        let was_open = self.pause_menu_open || self.density_menu_open;
        self.pause_menu_open = false;
        self.stop_all_armed = false;
        self.density_menu_open = false;
        was_open
    }
}

pub struct RootView {
    session: Entity<DesktopSession>,
    shell_ui: Entity<ShellUiState>,
    coordinator_ui: Entity<CoordinatorUiState>,
    focus: FocusHandle,
    _observe_session: Subscription,
    _observe_shell: Subscription,
    _observe_coordinator: Subscription,
}

impl RootView {
    pub fn new(
        session: Entity<DesktopSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell_ui = cx.new(|_| ShellUiState::default());
        let coordinator_ui = cx.new(|_| CoordinatorUiState::default());
        let observe_session = cx.observe(&session, |_, _, cx| cx.notify());
        let observe_shell = cx.observe(&shell_ui, |_, _, cx| cx.notify());
        let observe_coordinator = cx.observe(&coordinator_ui, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            session,
            shell_ui,
            coordinator_ui,
            focus,
            _observe_session: observe_session,
            _observe_shell: observe_shell,
            _observe_coordinator: observe_coordinator,
        }
    }

    pub fn session(&self) -> &Entity<DesktopSession> {
        &self.session
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let shell_ui = self.shell_ui.clone();
        let coordinator_ui = self.coordinator_ui.clone();
        let key_shell_ui = shell_ui.clone();
        let body = self.session.update(cx, |session, cx| {
            let layout = layout_for(session, width, height);
            div()
                .size_full()
                .on_key_down(cx.listener(move |s, event: &KeyDownEvent, window, cx| {
                    handle_key(s, &key_shell_ui, event, window, cx);
                }))
                .child(compose_with_state(
                    session,
                    &layout,
                    Some(&shell_ui),
                    Some(&coordinator_ui),
                    cx,
                ))
        });
        div()
            .track_focus(&self.focus)
            .size_full()
            .bg(theme::BG)
            .child(body)
    }
}

/// The session's current geometry for a window of `width`×`height` logical pixels.
pub fn layout_for(session: &DesktopSession, width: f32, height: f32) -> LayoutRects {
    compute_layout(
        width,
        height,
        session.density,
        session.sidebar_collapsed,
        session.active_tab,
        session.active_management.is_some(),
    )
}

/// Cmd/Ctrl+B folds rail, Cmd/Ctrl+1–6 tabs, Cmd/Ctrl+K palette, Shift+Cmd+P pause/resume, Escape unwinds top layer.
fn handle_key(
    session: &mut DesktopSession,
    shell_ui: &Entity<ShellUiState>,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) {
    let keystroke = &event.keystroke;
    if keystroke.key == "escape" {
        let closed_menu = shell_ui.update(cx, |ui, cx| {
            let closed = ui.close_menus();
            if closed {
                cx.notify();
            }
            closed
        });
        if !closed_menu {
            session.dismiss_top_layer(cx);
        }
        return;
    }
    if !keystroke.modifiers.secondary(cx) {
        return;
    }
    if keystroke.modifiers.shift {
        match keystroke.key.as_str() {
            "p" => {
                session.pause_or_resume_tree(cx);
                return;
            }
            "." => {
                shell_ui.update(cx, |ui, cx| {
                    ui.pause_menu_open = true;
                    ui.stop_all_armed = true;
                    ui.density_menu_open = false;
                    cx.notify();
                });
                return;
            }
            "o" => {
                let key = popout_key_for_active(session);
                session.open_or_focus_popout(key, window, cx);
                return;
            }
            _ => {}
        }
    }
    match keystroke.key.as_str() {
        "b" => session.toggle_sidebar(cx),
        "k" => session.toggle_command_palette(cx),
        digit => {
            if let Some(tab) = digit
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| PanelTab::ALL.get(i))
            {
                session.set_tab(*tab, cx);
            }
        }
    }
}

/// Composes every region at its rectangle and delegates bodies to the view modules.
pub fn compose(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    compose_with_state(session, layout, None, None, cx)
}

fn compose_with_state(
    session: &DesktopSession,
    layout: &LayoutRects,
    shell_ui: Option<&Entity<ShellUiState>>,
    coordinator_ui: Option<&Entity<CoordinatorUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let chrome_rect = match layout.rail {
        Some(rail) => Rect::new(
            rail.right(),
            layout.chrome.y,
            (layout.chrome.w - rail.right()).max(0.0),
            layout.chrome.h,
        ),
        None => layout.chrome,
    };
    let mut root = div()
        .relative()
        .size_full()
        .bg(theme::BG)
        .font_family(theme::FONT_SANS)
        .child(placed(chrome_rect).child(render_chrome(
            session,
            layout,
            chrome_rect,
            shell_ui,
            cx,
        )));
    if let Some(rail) = layout.rail {
        let full_rail = Rect::new(rail.x, 0.0, rail.w, layout.window.h);
        root = root.child(placed(full_rail).child(render_rail(session, layout, cx)));
    }
    match session.active_management {
        Some(view) => {
            let body = match view {
                ManagementView::Routing(_) => routing::render_routing(session, layout, cx),
                ManagementView::Environments(_) => {
                    environments::render_environments(session, layout, cx)
                }
                ManagementView::Onboarding(_) | ManagementView::NewMission => {
                    onboarding::render_onboarding(session, layout, cx)
                }
            };
            let area = management_area(layout);
            root = root.child(placed(area).child(body));
        }
        None => {
            root = root
                .child(
                    placed(layout.coordinator).child(render_coordinator_with_state(
                        session,
                        layout,
                        coordinator_ui,
                        cx,
                    )),
                )
                .child(placed(layout.panel).child(render_panel(session, layout, cx)));
            if layout.mode != LayoutMode::Portrait {
                root = root.child(
                    placed(Rect::new(
                        layout.panel.x,
                        layout.panel.y,
                        1.0,
                        layout.panel.h,
                    ))
                    .bg(theme::HAIRLINE),
                );
            }
        }
    }
    if let (Some(splitter), Some(grip)) = (layout.splitter, layout.splitter_grip) {
        root = root.child(
            placed(splitter)
                .bg(theme::NAV)
                .border_b_2()
                .border_color(theme::ACCENT)
                .child(
                    placed(local(grip, splitter))
                        .rounded(px(1.0))
                        .bg(theme::EDGE_IDLE),
                ),
        );
    }
    root = root.child(placed(layout.status).child(render_status(session, layout, cx)));
    if let Some(ui) = shell_ui {
        root = root.child(render_shell_dropdowns(session, layout, ui, cx));
    }
    root.child(overlays::render_overlays(session, layout, cx))
        .into_any_element()
}

fn management_area(layout: &LayoutRects) -> Rect {
    match (layout.management_list, layout.management_detail) {
        (Some(list), Some(detail)) => Rect::new(list.x, list.y, list.w + detail.w, list.h),
        (None, Some(detail)) => detail,
        _ => layout.panel,
    }
}

fn render_panel(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    match session.active_tab {
        PanelTab::Tree => tree::render_tree(session, layout, cx),
        PanelTab::Grid => grid::render_grid(session, layout, cx),
        PanelTab::Plan => plan::render_plan(session, layout, cx),
        PanelTab::Prs => prs::render_prs(session, layout, cx),
        PanelTab::NeedsYou => needs_you::render_needs_you(session, layout, cx),
        PanelTab::Details => details::render_details(session, layout, cx),
    }
}

fn popout_key_for_active(session: &DesktopSession) -> WindowKey {
    let mission_id = session.active_mission_id.clone();
    let (surface, target_id) = match session.active_tab {
        PanelTab::Tree => (PopoutSurface::Tree, "tree".to_owned()),
        PanelTab::Grid => (PopoutSurface::Grid, "grid".to_owned()),
        PanelTab::Plan => (PopoutSurface::Plan, "plan".to_owned()),
        PanelTab::Prs => (PopoutSurface::Prs, session.selected_pr_id.clone()),
        PanelTab::NeedsYou | PanelTab::Details => match &session.selected_agent_id {
            Some(agent_id) => (PopoutSurface::Agent, agent_id.clone()),
            None => (PopoutSurface::Tree, "tree".to_owned()),
        },
    };
    WindowKey {
        mission_id,
        surface,
        target_id,
    }
}

fn render_chrome(
    session: &DesktopSession,
    layout: &LayoutRects,
    chrome_rect: Rect,
    shell_ui: Option<&Entity<ShellUiState>>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;

    let mut left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .h_full()
        .px(px(12.0));

    if layout.mode == LayoutMode::Portrait {
        left = left.child(brand::pin_block_mark(18.0));
    } else {
        left = left.child(
            div()
                .id("chrome-sidebar-toggle")
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.0))
                .rounded(px(6.0))
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child("◧")
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_sidebar(cx))),
        );
    }

    if let Some(mgmt) = session.active_management {
        let title = management_header_title(mgmt);
        left = left.child(
            components::text(theme::size::CHROME + bump, theme::INK, title)
                .font_weight(FontWeight::SEMIBOLD),
        );
        let back_btn = components::secondary_button("chrome-back-mission", "← Back to mission")
            .h(px(26.0))
            .px(px(10.0))
            .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                s.open_management(None, cx);
            }));
        return div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .size_full()
            .pr(px(12.0))
            .bg(theme::NAV)
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(left)
            .child(back_btn)
            .into_any_element();
    }

    let mission = session
        .active_mission()
        .map_or("Live courier tracking", |m| m.title.as_str())
        .to_owned();
    let paused = session.is_paused();
    let guided = session.density == DensityMode::Guided;
    let requests = session.snapshot.open_requests().len();
    let stage_label = if guided {
        "Build · 1/4"
    } else {
        "Build · 4/6"
    };

    let pause_ui = shell_ui.cloned();
    let split_pause = div()
        .flex()
        .flex_row()
        .items_center()
        .w(px(146.0))
        .h(px(28.0))
        .rounded(px(7.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .overflow_hidden()
        .child(
            div()
                .id("pause-tree")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .px(px(8.0))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if paused { theme::ACCENT } else { theme::BODY })
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .cursor_pointer()
                .child(if paused { "Resume Tree" } else { "Pause Tree" })
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.pause_or_resume_tree(cx))),
        )
        .child(div().w(px(1.0)).h_full().bg(theme::CARD_EDGE))
        .child(
            div()
                .id("pause-tree-chevron")
                .w(px(26.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::MUTED)
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .cursor_pointer()
                .child("▾")
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(ui) = &pause_ui {
                        ui.update(cx, |s, cx| {
                            s.pause_menu_open = !s.pause_menu_open;
                            s.stop_all_armed = false;
                            s.density_menu_open = false;
                            cx.notify();
                        });
                    }
                })),
        );

    left = left
        .child(
            components::text(theme::size::CHROME + bump, theme::INK, mission)
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            components::pill_chip(stage_label, false)
                .id("chrome-stage-pill")
                .cursor_pointer()
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.active_details = DetailsSubView::Stages;
                    s.set_tab(PanelTab::Details, cx);
                })),
        )
        .child(split_pause);

    if paused {
        left = left.child(
            div()
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .bg(theme::STATUS_PURPLE)
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::ACCENT)
                .child("Paused · 6 checkpoints saved"),
        );
    }

    let visible_tabs: &[PanelTab] = if guided {
        &[
            PanelTab::Tree,
            PanelTab::Plan,
            PanelTab::NeedsYou,
            PanelTab::Details,
        ]
    } else {
        &PanelTab::ALL
    };

    let mut tabs = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .h_full()
        .children(visible_tabs.iter().copied().map(|tab| {
            let active = session.active_tab == tab && session.active_management.is_none();
            let mut tab_el = div()
                .id(SharedString::from(format!("tab-{}", tab.label())))
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .h_full()
                .px(px(10.0))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { theme::INK } else { theme::MUTED })
                .hover(|s| s.text_color(theme::INK))
                .cursor_pointer()
                .child(tab.label())
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| s.set_tab(tab, cx)));

            if tab == PanelTab::NeedsYou && requests > 0 {
                tab_el = tab_el.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(18.0))
                        .min_w(px(18.0))
                        .px(px(5.0))
                        .rounded_full()
                        .bg(theme::STATUS_WARN)
                        .font_family(theme::FONT_MONO)
                        .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                        .text_color(AgentState::NeedsYou.color())
                        .child(format!("{requests}")),
                );
            }
            if active {
                tab_el = tab_el.child(
                    div()
                        .absolute()
                        .left(px(6.0))
                        .right(px(6.0))
                        .bottom(px(0.0))
                        .h(px(2.0))
                        .bg(theme::ACCENT),
                );
            }
            tab_el
        }));

    if guided {
        let density_ui = shell_ui.cloned();
        tabs = tabs.child(
            div()
                .id("chrome-density-toggle")
                .ml(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(theme::RAISED)
                .border_1()
                .border_color(theme::LINE)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::BODY)
                .cursor_pointer()
                .child("Guided ▾")
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    if let Some(ui) = &density_ui {
                        ui.update(cx, |u, cx| {
                            u.density_menu_open = !u.density_menu_open;
                            u.pause_menu_open = false;
                            cx.notify();
                        });
                    } else {
                        s.set_density(DensityMode::Dense, cx);
                    }
                })),
        );
    }

    let popout_btn = components::secondary_button("chrome-popout", "↗ Pop out")
        .h(px(26.0))
        .px(px(10.0))
        .on_click(cx.listener(|s, _: &ClickEvent, window, cx| {
            let key = popout_key_for_active(s);
            let prev = s.previous_tab;
            s.open_or_focus_popout(key, window, cx);
            if prev != s.active_tab {
                s.set_tab(prev, cx);
            }
        }));

    let mut right = div()
        .absolute()
        .right(px(12.0))
        .top(px(0.0))
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0));

    if !guided {
        let density_ui = shell_ui.cloned();
        right = right.child(
            div()
                .id("chrome-density-toggle-dense")
                .flex()
                .items_center()
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::HAIRLINE)
                .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child("Dense ▾")
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    if let Some(ui) = &density_ui {
                        ui.update(cx, |u, cx| {
                            u.density_menu_open = !u.density_menu_open;
                            u.pause_menu_open = false;
                            cx.notify();
                        });
                    } else {
                        s.set_density(DensityMode::Guided, cx);
                    }
                })),
        );
    }
    right = right.child(popout_btn);

    let tabs_rect = if layout.mode == LayoutMode::Portrait {
        Rect::new(
            (chrome_rect.w * 0.44).round(),
            0.0,
            (chrome_rect.w * 0.44).round(),
            chrome_rect.h,
        )
    } else {
        Rect::new(
            (layout.panel.x - chrome_rect.x + 8.0).max(0.0),
            0.0,
            (layout.panel.w - 170.0).max(160.0),
            chrome_rect.h,
        )
    };

    div()
        .relative()
        .size_full()
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(left)
        .child(placed(tabs_rect).child(tabs))
        .child(right)
        .into_any_element()
}

fn management_header_title(view: ManagementView) -> &'static str {
    match view {
        ManagementView::Routing(_) => "Routing & Accounts",
        ManagementView::Environments(_) => "Environments",
        ManagementView::Onboarding(_) => "Onboarding",
        ManagementView::NewMission => "New mission",
    }
}

fn render_shell_dropdowns(
    session: &DesktopSession,
    layout: &LayoutRects,
    shell_ui: &Entity<ShellUiState>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let ui = shell_ui.read(cx);
    let pause_open = ui.pause_menu_open;
    let stop_armed = ui.stop_all_armed;
    let density_open = ui.density_menu_open;
    if !pause_open && !density_open {
        return div().into_any_element();
    }
    let bump = layout.type_bump;
    let paused = session.is_paused();
    let dismiss_ui = shell_ui.clone();

    let mut layer = div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .size_full()
        .child(
            placed(layout.window)
                .id("shell-dropdown-backdrop")
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    dismiss_ui.update(cx, |s, cx| {
                        s.close_menus();
                        cx.notify();
                    });
                })),
        );

    if pause_open {
        let menu_x = if layout.mode == LayoutMode::Portrait {
            180.0
        } else {
            240.0
        };
        let menu_h = if stop_armed { 166.0 } else { 126.0 };
        let ui_pause = shell_ui.clone();
        let ui_resume = shell_ui.clone();
        let ui_stop = shell_ui.clone();
        let ui_confirm = shell_ui.clone();

        let mut menu = components::l5_surface()
            .flex()
            .flex_col()
            .size_full()
            .p(px(6.0))
            .gap(px(2.0))
            .child(
                div()
                    .id("menu-pause-tree")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(theme::RAISED))
                    .cursor_pointer()
                    .child(components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        if paused { "Resume Tree" } else { "Pause Tree" },
                    ))
                    .child(components::keycap("⇧⌘P"))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.pause_or_resume_tree(cx);
                        ui_pause.update(cx, |u, cx| {
                            u.close_menus();
                            cx.notify();
                        });
                    })),
            )
            .child(
                div()
                    .id("menu-resume-all")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(theme::RAISED))
                    .cursor_pointer()
                    .child(components::text(
                        theme::size::CHROME + bump,
                        theme::BODY,
                        "Resume all",
                    ))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.resume_all_recovery(cx);
                        ui_resume.update(cx, |u, cx| {
                            u.close_menus();
                            cx.notify();
                        });
                    })),
            )
            .child(components::hairline_h().my(px(4.0)))
            .child(
                div()
                    .id("menu-stop-all")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .text_color(if stop_armed {
                        theme::DANGER
                    } else {
                        theme::BODY
                    })
                    .hover(|s| s.bg(theme::STATUS_RED).text_color(theme::DANGER))
                    .cursor_pointer()
                    .child(
                        div()
                            .text_size(theme::type_px(theme::size::CHROME, bump))
                            .child("Stop all agents"),
                    )
                    .child(components::keycap("⇧⌘."))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        ui_stop.update(cx, |u, cx| {
                            u.stop_all_armed = true;
                            cx.notify();
                        });
                    })),
            );

        if stop_armed {
            menu = menu.child(
                div()
                    .id("menu-stop-all-confirm")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .bg(theme::STATUS_RED)
                    .cursor_pointer()
                    .child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            theme::DANGER,
                            "Confirm stop all active agents",
                        )
                        .font_weight(FontWeight::MEDIUM),
                    )
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        if let Some(root) = s.coordinator_agent_id() {
                            s.stop_agent(&root, cx);
                        }
                        ui_confirm.update(cx, |u, cx| {
                            u.close_menus();
                            cx.notify();
                        });
                    })),
            );
        }

        layer = layer
            .child(placed(Rect::new(menu_x, layout.chrome.h + 4.0, 240.0, menu_h)).child(menu));
    }

    if density_open {
        let menu_x = (layout.window.w - 220.0).max(16.0);
        let ui_g = shell_ui.clone();
        let ui_d = shell_ui.clone();
        let menu = components::l5_surface()
            .flex()
            .flex_col()
            .size_full()
            .p(px(6.0))
            .gap(px(2.0))
            .child(
                div()
                    .id("density-opt-guided")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(theme::RAISED))
                    .cursor_pointer()
                    .child(components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        "Guided",
                    ))
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::ACCENT,
                        if session.density == DensityMode::Guided {
                            "✓"
                        } else {
                            ""
                        },
                    ))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.set_density(DensityMode::Guided, cx);
                        ui_g.update(cx, |u, cx| {
                            u.close_menus();
                            cx.notify();
                        });
                    })),
            )
            .child(
                div()
                    .id("density-opt-dense")
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(theme::RAISED))
                    .cursor_pointer()
                    .child(components::text(
                        theme::size::CHROME + bump,
                        theme::INK,
                        "Dense",
                    ))
                    .child(components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::ACCENT,
                        if session.density == DensityMode::Dense {
                            "✓"
                        } else {
                            ""
                        },
                    ))
                    .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                        s.set_density(DensityMode::Dense, cx);
                        ui_d.update(cx, |u, cx| {
                            u.close_menus();
                            cx.notify();
                        });
                    })),
            );
        layer =
            layer.child(placed(Rect::new(menu_x, layout.chrome.h + 4.0, 176.0, 76.0)).child(menu));
    }

    layer.into_any_element()
}

fn render_rail(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    if layout.folded {
        return render_folded_rail(session, layout, cx);
    }
    let bump = layout.type_bump;
    let requests = session.snapshot.open_requests().len();
    let active_mgmt = session.active_management;

    let brand_row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_none()
        .h(px(crate::layout::CHROME_H))
        .px(px(12.0))
        .mb(px(10.0))
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(brand::pin_block_mark(24.0))
                .child(
                    components::text(theme::size::HEADING + bump, theme::INK, "Akort")
                        .font_weight(FontWeight::SEMIBOLD),
                ),
        );

    let new_mission_btn = div()
        .id("rail-new-mission")
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .h(px(32.0))
        .mx(px(10.0))
        .mb(px(8.0))
        .rounded(px(8.0))
        .bg(theme::TILE)
        .border_1()
        .border_color(theme::LINE)
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .text_size(theme::type_px(theme::size::CHROME, bump))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::INK)
        .cursor_pointer()
        .child("+ New mission")
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
            s.open_management(Some(ManagementView::NewMission), cx);
        }));

    let search_row = div()
        .id("rail-search")
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(30.0))
        .mx(px(8.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
        .text_size(theme::type_px(theme::size::CHROME, bump))
        .text_color(theme::MUTED)
        .cursor_pointer()
        .child("Search")
        .child(components::keycap("⌘K"))
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_command_palette(cx)));

    let needs_active =
        session.active_tab == PanelTab::NeedsYou && session.active_management.is_none();
    let mut needs_row = div()
        .id("rail-needs-you")
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(30.0))
        .mx(px(8.0))
        .px(px(10.0))
        .rounded(px(6.0))
        .bg(if needs_active {
            theme::RAISED
        } else {
            theme::BG
        })
        .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
        .text_size(theme::type_px(theme::size::CHROME, bump))
        .text_color(if needs_active {
            theme::INK
        } else {
            theme::MUTED
        })
        .cursor_pointer()
        .child("Needs you")
        .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.set_tab(PanelTab::NeedsYou, cx)));

    if requests > 0 {
        needs_row = needs_row.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .h(px(18.0))
                .min_w(px(20.0))
                .px(px(6.0))
                .rounded_full()
                .bg(theme::STATUS_WARN)
                .font_family(theme::FONT_MONO)
                .text_size(theme::type_px(theme::size::MONO_COUNTER, bump))
                .text_color(AgentState::NeedsYou.color())
                .child(format!("{requests}")),
        );
    }

    let project_groups = grouped_missions(session);
    let mut projects_list = div()
        .id("rail-projects-scroll")
        .flex_1()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .pt(px(10.0))
        .gap(px(8.0))
        .child(components::section_label("PROJECTS").px(px(14.0)));

    for group in project_groups {
        let mut section = div().flex().flex_col().gap(px(2.0)).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(14.0))
                .py(px(2.0))
                .child(
                    components::text(theme::size::CHROME_SMALL + bump, theme::BODY, group.name)
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(theme::PANEL)
                        .border_1()
                        .border_color(theme::HAIRLINE)
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::TERTIARY,
                            group.host.clone(),
                        )),
                ),
        );

        for (id, title) in group.missions {
            let active = id == session.active_mission_id && active_mgmt.is_none();
            let summary = mission_status_summary(session, &id, &group.host);
            let mut row = div()
                .id(SharedString::from(format!("rail-mission-{id}")))
                .relative()
                .flex()
                .flex_col()
                .justify_center()
                .min_w_0()
                .gap(px(2.0))
                .py(px(6.0))
                .mx(px(8.0))
                .px(px(10.0))
                .rounded(px(8.0))
                .cursor_pointer();
            if active {
                row = row.bg(theme::RAISED).child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(7.0))
                        .bottom(px(7.0))
                        .w(px(3.0))
                        .rounded(px(2.0))
                        .bg(theme::ACCENT),
                );
            } else {
                row = row.hover(|s| s.bg(theme::PANEL));
            }
            section = section.child(
                row.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::type_px(theme::size::CHROME, bump))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active { theme::INK } else { theme::BODY })
                        .child(title),
                )
                .child(
                    components::text(theme::size::CHROME_SMALL + bump, theme::MUTED, summary)
                        .w_full()
                        .min_w_0()
                        .truncate(),
                )
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.select_mission(id.clone(), cx);
                })),
            );
        }
        projects_list = projects_list.child(section);
    }

    let bottom_items = [
        (
            "rail-routing",
            "Routing & Accounts",
            ManagementView::Routing(RoutingTab::Pools),
            matches!(active_mgmt, Some(ManagementView::Routing(_))),
        ),
        (
            "rail-envs",
            "Environments",
            ManagementView::Environments(EnvTab::Machines),
            matches!(active_mgmt, Some(ManagementView::Environments(_))),
        ),
        (
            "rail-settings",
            if session.density == DensityMode::Guided {
                "Onboarding"
            } else {
                "Settings"
            },
            ManagementView::Onboarding(OnboardingStep::Connect),
            matches!(active_mgmt, Some(ManagementView::Onboarding(_))),
        ),
    ];

    let bottom_nav = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .pt(px(8.0))
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .children(bottom_items.into_iter().map(|(id, label, view, active)| {
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .h(px(30.0))
                .mx(px(8.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .bg(if active { theme::RAISED } else { theme::BG })
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .text_color(if active { theme::INK } else { theme::MUTED })
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.open_management(Some(view), cx);
                }))
        }));

    div()
        .flex()
        .flex_col()
        .size_full()
        .bg(theme::BG)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .pb(px(10.0))
        .child(brand_row)
        .child(new_mission_btn)
        .child(search_row)
        .child(needs_row)
        .child(projects_list)
        .child(bottom_nav)
        .into_any_element()
}

fn mission_status_summary(session: &DesktopSession, mission_id: &str, host: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(counts) = session
        .snapshot
        .missions
        .get(mission_id)
        .and_then(|m| m.counts.as_ref())
    {
        if counts.running > 0 {
            parts.push(format!("{} Running", counts.running));
        }
        if counts.waiting > 0 {
            parts.push(format!("{} Waiting", counts.waiting));
        }
        if parts.len() < 2 && counts.needs_you > 0 {
            parts.push(format!("{} Needs you", counts.needs_you));
        }
        if parts.is_empty() && counts.done > 0 {
            parts.push(format!("{} Done", counts.done));
        }
    }
    if host != "Local" {
        parts.push("SSH".to_owned());
    }
    if parts.is_empty() {
        "Idle".to_owned()
    } else {
        parts.join(" · ")
    }
}

fn render_folded_rail(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let requests = session.snapshot.open_requests().len();
    let active_project = session
        .active_mission()
        .map(|m| m.project_id.as_str())
        .unwrap_or(PROJECT_ATLAS);

    let monograms = [
        ("A", PROJECT_ATLAS, MISSION_LIVE),
        ("B", PROJECT_BEACON, MISSION_USAGE),
    ];

    let mut rail = div()
        .flex()
        .flex_col()
        .items_center()
        .size_full()
        .bg(theme::NAV)
        .border_r_1()
        .border_color(theme::HAIRLINE)
        .py(px(10.0))
        .gap(px(8.0))
        .child(
            div()
                .id("folded-brand")
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.0))
                .rounded(px(8.0))
                .hover(|s| s.bg(theme::RAISED))
                .cursor_pointer()
                .child(brand::pin_block_mark(24.0))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_sidebar(cx))),
        )
        .child(
            div()
                .id("folded-new")
                .flex()
                .items_center()
                .justify_center()
                .size(px(34.0))
                .rounded(px(8.0))
                .bg(theme::TILE)
                .border_1()
                .border_color(theme::LINE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .text_size(theme::type_px(theme::size::HEADING, bump))
                .text_color(theme::INK)
                .cursor_pointer()
                .child("+")
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.open_management(Some(ManagementView::NewMission), cx);
                })),
        )
        .child(
            div()
                .id("folded-search")
                .flex()
                .items_center()
                .justify_center()
                .size(px(34.0))
                .rounded(px(8.0))
                .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .text_color(theme::MUTED)
                .cursor_pointer()
                .child("⌘K")
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| s.toggle_command_palette(cx))),
        )
        .child(
            div()
                .id("folded-needs")
                .flex()
                .items_center()
                .justify_center()
                .size(px(34.0))
                .rounded(px(8.0))
                .bg(if requests > 0 {
                    theme::STATUS_WARN
                } else {
                    theme::NAV
                })
                .text_size(theme::type_px(theme::size::CHROME, bump))
                .text_color(AgentState::NeedsYou.color())
                .cursor_pointer()
                .child(if requests > 0 {
                    format!("{requests}")
                } else {
                    "◈".to_owned()
                })
                .on_click(
                    cx.listener(|s, _: &ClickEvent, _, cx| s.set_tab(PanelTab::NeedsYou, cx)),
                ),
        )
        .child(components::hairline_h().w(px(32.0)));

    for (letter, project_id, mission_id) in monograms {
        let active = active_project == project_id && session.active_management.is_none();
        let target_mission = mission_id.to_owned();
        let mut tile = div()
            .id(SharedString::from(format!("folded-proj-{letter}")))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .size(px(36.0))
            .rounded(px(8.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(theme::type_px(theme::size::CHROME, bump))
            .text_color(if active { theme::INK } else { theme::MUTED })
            .cursor_pointer()
            .child(letter);
        if active {
            tile = tile.bg(theme::RAISED).child(
                div()
                    .absolute()
                    .left(px(-12.0))
                    .top(px(8.0))
                    .w(px(3.0))
                    .h(px(20.0))
                    .rounded(px(2.0))
                    .bg(theme::ACCENT),
            );
        } else {
            tile = tile.hover(|s| s.bg(theme::PANEL).text_color(theme::BODY));
        }
        rail = rail.child(tile.on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
            s.select_mission(target_mission.clone(), cx);
        })));
    }

    rail = rail.child(div().flex_1()).child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id("folded-routing")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.0))
                    .rounded(px(8.0))
                    .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                    .text_color(theme::MUTED)
                    .cursor_pointer()
                    .child("⇄")
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.open_management(Some(ManagementView::Routing(RoutingTab::Pools)), cx);
                    })),
            )
            .child(
                div()
                    .id("folded-envs")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.0))
                    .rounded(px(8.0))
                    .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                    .text_color(theme::MUTED)
                    .cursor_pointer()
                    .child("◎")
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
                    })),
            )
            .child(
                div()
                    .id("folded-settings")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(34.0))
                    .rounded(px(8.0))
                    .hover(|s| s.bg(theme::RAISED).text_color(theme::INK))
                    .text_color(theme::MUTED)
                    .cursor_pointer()
                    .child("⚙")
                    .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                        s.open_management(
                            Some(ManagementView::Onboarding(OnboardingStep::Connect)),
                            cx,
                        );
                    })),
            ),
    );

    rail.into_any_element()
}

struct ProjectGroup {
    name: String,
    host: String,
    missions: Vec<(String, String)>,
}

fn grouped_missions(session: &DesktopSession) -> Vec<ProjectGroup> {
    let mut atlas = Vec::new();
    let mut beacon = Vec::new();
    let mut other = Vec::new();

    let preferred_order = [MISSION_LIVE, MISSION_SEARCH, MISSION_IMPORT, MISSION_USAGE];
    for id in preferred_order {
        if let Some(m) = session.snapshot.missions.get(id)
            && !m.archived
        {
            let entry = (id.to_owned(), m.title.clone());
            match m.project_id.as_str() {
                PROJECT_ATLAS => atlas.push(entry),
                PROJECT_BEACON => beacon.push(entry),
                _ => other.push(entry),
            }
        }
    }
    for (id, m) in session.snapshot.missions.iter() {
        if m.archived || preferred_order.contains(&id.as_str()) {
            continue;
        }
        let entry = (id.clone(), m.title.clone());
        match m.project_id.as_str() {
            PROJECT_ATLAS => atlas.push(entry),
            PROJECT_BEACON => beacon.push(entry),
            _ => other.push(entry),
        }
    }

    let mut groups = Vec::new();
    if !atlas.is_empty() {
        groups.push(ProjectGroup {
            name: "Atlas".to_owned(),
            host: "Local".to_owned(),
            missions: atlas,
        });
    }
    if !beacon.is_empty() {
        groups.push(ProjectGroup {
            name: "Beacon".to_owned(),
            host: "Studio".to_owned(),
            missions: beacon,
        });
    }
    if !other.is_empty() {
        groups.push(ProjectGroup {
            name: "Other".to_owned(),
            host: "Local".to_owned(),
            missions: other,
        });
    }
    groups
}

fn render_status(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let snapshot = &session.snapshot;
    let env_label = if snapshot.environment_id == ENV_LOCAL {
        "Local".to_owned()
    } else {
        snapshot
            .environments
            .get(&snapshot.environment_id)
            .map_or_else(|| snapshot.environment_id.clone(), |e| e.name.clone())
    };
    let latency = match snapshot
        .environments
        .get(&snapshot.environment_id)
        .and_then(|e| e.latency_ms)
    {
        Some(0) | None => "12 ms".to_owned(),
        Some(ms) => format!("{ms} ms"),
    };
    let size = theme::size::MONO_COUNTER + bump;

    let mut left = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .id("status-env")
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(theme::RAISED))
                .cursor_pointer()
                .child(components::mono(
                    size,
                    theme::MUTED,
                    format!("{env_label} · {latency}"),
                ))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.open_management(Some(ManagementView::Environments(EnvTab::Machines)), cx);
                })),
        )
        .child(components::mono(size, theme::LINE, "|"))
        .child(
            div()
                .id("status-resources")
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .bg(theme::PANEL)
                .border_1()
                .border_color(theme::HAIRLINE)
                .hover(|s| s.border_color(theme::HOVER_EDGE))
                .cursor_pointer()
                .child(components::mono(size, theme::BODY, "Resources"))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.active_details = DetailsSubView::Resources;
                    s.set_tab(PanelTab::Details, cx);
                })),
        )
        .child(components::mono(size, theme::LINE, "|"))
        .child(
            div()
                .id("status-usage")
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(theme::RAISED))
                .cursor_pointer()
                .child(components::mono(
                    size,
                    theme::MUTED,
                    "1.24M tok · 86% cached · $8.42",
                ))
                .on_click(cx.listener(|s, _: &ClickEvent, _, cx| {
                    s.open_management(Some(ManagementView::Routing(RoutingTab::Usage)), cx);
                })),
        );

    if let Some(error) = &session.last_error {
        left = left.child(components::mono(size, theme::DANGER, error.clone()).truncate());
    }

    let backend_text = session.backend_label.clone();
    let right = div()
        .flex()
        .items_center()
        .h(px(20.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::LINE)
        .child(components::mono(size, theme::TERTIARY, backend_text));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .size_full()
        .px(px(12.0))
        .bg(theme::NAV)
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(left)
        .child(right)
        .into_any_element()
}
