//! Pop-out window: one surface of the shared session in its own OS window; closing it never stops work.

use akort_client::shadow::atlas::{ENV_LOCAL, PROJECT_ATLAS, PROJECT_BEACON};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};

use crate::brand;
use crate::components;
use crate::layout::{CHROME_H, LayoutRects, PANEL_TOOLBAR_H, Rect, popout_layout};
use crate::session::{DesktopSession, PanelTab, PopoutSurface, WindowKey};
use crate::theme;
use crate::views::{coordinator, grid, placed, plan, prs, tree};

pub struct PopoutView {
    session: Entity<DesktopSession>,
    key: WindowKey,
    focus: FocusHandle,
    _observe: Subscription,
}

impl PopoutView {
    pub fn new(
        session: Entity<DesktopSession>,
        key: WindowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&session, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            session,
            key,
            focus,
            _observe: observe,
        }
    }

    pub fn key(&self) -> &WindowKey {
        &self.key
    }
}

impl Render for PopoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let (width, height) = (f32::from(viewport.width), f32::from(viewport.height));
        let mut layout = popout_layout(width, height);
        layout.chrome = Rect::new(0.0, 0.0, width.round(), CHROME_H);
        let panel_h = (height.round() - CHROME_H).max(0.0);
        layout.panel = Rect::new(0.0, CHROME_H, width.round(), panel_h);
        let (panel_toolbar, panel_body) = layout.panel.take_top(PANEL_TOOLBAR_H);
        layout.panel_toolbar = panel_toolbar;
        layout.panel_body = panel_body;

        let key = self.key.clone();
        let key_for_keys = key.clone();
        let body = self.session.update(cx, |session, cx| {
            let chrome = render_popout_chrome(session, &key, &layout, cx);
            let surface = render_surface(session, &key, &layout, cx);
            div()
                .relative()
                .size_full()
                .bg(theme::BG)
                .font_family(theme::FONT_SANS)
                .on_key_down(cx.listener(move |s, event: &KeyDownEvent, window, cx| {
                    let ks = &event.keystroke;
                    if ks.key == "escape" {
                        s.dismiss_top_layer(cx);
                    } else if ks.modifiers.secondary(cx) && ks.key == "w" {
                        return_to_main(s, &key_for_keys, window, cx);
                    }
                }))
                .child(placed(layout.chrome).child(chrome))
                .child(placed(layout.panel).child(surface))
        });
        div()
            .track_focus(&self.focus)
            .size_full()
            .bg(theme::BG)
            .child(body)
    }
}

fn return_to_main(
    session: &mut DesktopSession,
    key: &WindowKey,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) {
    session.active_mission_id = key.mission_id.clone();
    session.active_management = None;
    match key.surface {
        PopoutSurface::Tree => session.set_tab(PanelTab::Tree, cx),
        PopoutSurface::Grid => session.set_tab(PanelTab::Grid, cx),
        PopoutSurface::Plan => session.set_tab(PanelTab::Plan, cx),
        PopoutSurface::Prs => {
            session.selected_pr_id = key.target_id.clone();
            session.set_tab(PanelTab::Prs, cx);
        }
        PopoutSurface::Agent => {
            session.select_agent(Some(key.target_id.clone()), cx);
        }
    }
    session.window_registry.remove(key);
    cx.notify();
    window.remove_window();
}

fn render_popout_chrome(
    session: &DesktopSession,
    key: &WindowKey,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let breadcrumb = popout_breadcrumb(session, key);
    let return_key = key.clone();

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .size_full()
        .px(px(14.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .overflow_hidden()
                .child(brand::pin_block_mark(18.0))
                .child(
                    components::text(theme::size::CHROME + bump, theme::INK, breadcrumb)
                        .font_weight(FontWeight::MEDIUM)
                        .truncate(),
                ),
        )
        .child(
            components::secondary_button("popout-return", "Return to main window")
                .h(px(26.0))
                .px(px(10.0))
                .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                    return_to_main(s, &return_key, window, cx);
                })),
        )
        .into_any_element()
}

fn popout_breadcrumb(session: &DesktopSession, key: &WindowKey) -> String {
    let mission = session.snapshot.missions.get(&key.mission_id);
    let project_name = match mission.map(|m| m.project_id.as_str()) {
        Some(PROJECT_ATLAS) => "Atlas",
        Some(PROJECT_BEACON) => "Beacon",
        Some(other) => other,
        None => "Atlas",
    };
    let mission_title = mission.map_or(key.mission_id.as_str(), |m| m.title.as_str());
    let target = match key.surface {
        PopoutSurface::Agent => session
            .agent(&key.target_id)
            .map_or(key.target_id.as_str(), |a| a.title.as_str()),
        surface => surface.label(),
    };
    let machine = if session.snapshot.environment_id == ENV_LOCAL {
        "Local"
    } else {
        session
            .snapshot
            .environments
            .get(&session.snapshot.environment_id)
            .map_or(session.snapshot.environment_id.as_str(), |e| {
                e.name.as_str()
            })
    };
    format!("{project_name} · {mission_title} · {target} · {machine}")
}

/// Renders the pop-out's surface into `layout.panel`.
pub fn render_surface(
    session: &DesktopSession,
    key: &WindowKey,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    match key.surface {
        PopoutSurface::Tree => tree::render_tree(session, layout, cx),
        PopoutSurface::Grid => grid::render_grid(session, layout, cx),
        PopoutSurface::Plan => plan::render_plan(session, layout, cx),
        PopoutSurface::Prs => prs::render_prs(session, layout, cx),
        PopoutSurface::Agent => coordinator::render_agent_surface(
            session,
            &key.target_id,
            layout.panel,
            layout.type_bump,
            cx,
        ),
    }
}
