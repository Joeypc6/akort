//! Pop-out window: one surface of the shared session in its own OS window; closing it never stops work.

use akort_client::shadow::atlas::{ENV_LOCAL, PROJECT_ATLAS, PROJECT_BEACON};
use akort_client::{Collection, InterestSpec};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render,
    StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};

use crate::brand;
use crate::components;
use crate::layout::{CHROME_H, LayoutRects, PANEL_TOOLBAR_H, Rect, popout_layout};
use crate::session::{DesktopSession, PanelTab, PopoutSurface, PrSubTab, WindowKey};
use crate::theme;
use crate::v1;
use crate::views::prs::PrInteractionTarget;
use crate::views::tree::{TreeCache, TreeInteractionTarget, TreeViewState};
use crate::views::{coordinator, grid, placed, plan, prs, tree};

/// Window-local view state; only this pop-out's handlers mutate it.
#[derive(Debug, Default)]
pub struct PopoutLocalState {
    pub mission_id: String,
    pub tree: TreeViewState,
    pub cache: TreeCache,
    pub selected_pr_id: String,
    pub pr_sub_tab: PrSubTab,
    pub pr_diff_open: bool,
}

impl PopoutLocalState {
    pub fn dismiss_local_layer(&mut self) -> bool {
        if self.pr_diff_open {
            self.pr_diff_open = false;
            if self.pr_sub_tab == PrSubTab::Changes {
                self.pr_sub_tab = PrSubTab::Overview;
            }
            return true;
        }
        self.tree.selected_agent_id.take().is_some()
    }
}

pub struct PopoutView {
    session: Entity<DesktopSession>,
    key: WindowKey,
    local: Entity<PopoutLocalState>,
    focus: FocusHandle,
    _observe: Subscription,
    _observe_local: Subscription,
}

impl PopoutView {
    /// Opens a per-window agents interest for `key.mission_id` and closes it when this view is released.
    pub fn new(
        session: Entity<DesktopSession>,
        key: WindowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&session, |_, _, cx| cx.notify());
        let (selected_pr_id, pr_sub_tab, pr_diff_open) = {
            let s = session.read(cx);
            let pr_id = if matches!(key.surface, PopoutSurface::Prs) && !key.target_id.is_empty() {
                key.target_id.clone()
            } else {
                s.selected_pr_id.clone()
            };
            (pr_id, s.pr_sub_tab, s.pr_diff_open)
        };
        let local = cx.new(|_| PopoutLocalState {
            mission_id: key.mission_id.clone(),
            tree: TreeViewState {
                selected_agent_id: matches!(key.surface, PopoutSurface::Agent)
                    .then(|| key.target_id.clone()),
                ..TreeViewState::default()
            },
            cache: TreeCache::default(),
            selected_pr_id,
            pr_sub_tab,
            pr_diff_open,
        });
        let observe_local = cx.observe(&local, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        let store = session.read(cx).store.clone();
        let interest_id = popout_interest_id(&key);
        let root_id = session
            .read(cx)
            .snapshot
            .missions
            .get(&key.mission_id)
            .map(|m| m.root_id.clone())
            .unwrap_or_default();
        store.open_interest(InterestSpec {
            interest_id: interest_id.clone(),
            collection: Collection::Agents,
            target: v1::Target {
                mission_id: Some(key.mission_id.clone()),
                entity_id: (!root_id.is_empty()).then_some(root_id),
                ..Default::default()
            },
            filter: String::new(),
            page_size: 200,
        });
        cx.on_release(move |_, _| store.close_interest(&interest_id))
            .detach();

        Self {
            session,
            key,
            local,
            focus,
            _observe: observe,
            _observe_local: observe_local,
        }
    }

    pub fn key(&self) -> &WindowKey {
        &self.key
    }

    pub fn local_state(&self) -> &Entity<PopoutLocalState> {
        &self.local
    }
}

pub fn popout_interest_id(key: &WindowKey) -> String {
    format!("popout-{}-tree", key.interest_suffix())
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
        let local = self.local.clone();
        let local_for_keys = local.clone();
        let body = self.session.update(cx, |session, cx| {
            let chrome = render_popout_chrome(session, &key, &local, &layout, cx);
            let surface = render_surface(session, &key, &layout, &local, cx);
            div()
                .relative()
                .size_full()
                .bg(theme::BG)
                .font_family(theme::FONT_SANS)
                .on_key_down(cx.listener(move |s, event: &KeyDownEvent, window, cx| {
                    let ks = &event.keystroke;
                    if ks.key == "escape" {
                        local_for_keys.update(cx, |local, cx| {
                            if local.dismiss_local_layer() {
                                cx.notify();
                            }
                        });
                    } else if ks.modifiers.secondary(cx) && ks.key == "w" {
                        return_to_main(s, &key_for_keys, &local_for_keys, window, cx);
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
    local: &Entity<PopoutLocalState>,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) {
    session.select_mission(key.mission_id.clone(), cx);
    match key.surface {
        PopoutSurface::Tree => session.set_tab(PanelTab::Tree, cx),
        PopoutSurface::Grid => session.set_tab(PanelTab::Grid, cx),
        PopoutSurface::Plan => session.set_tab(PanelTab::Plan, cx),
        PopoutSurface::Prs => {
            let pr = local.read(cx);
            session.selected_pr_id = pr.selected_pr_id.clone();
            session.pr_sub_tab = pr.pr_sub_tab;
            session.pr_diff_open = pr.pr_diff_open;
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
    local: &Entity<PopoutLocalState>,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let breadcrumb = popout_breadcrumb(session, key);
    let return_key = key.clone();
    let return_local = local.clone();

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
                    return_to_main(s, &return_key, &return_local, window, cx);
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

/// Renders the pop-out's surface into `layout.panel`, bound to `key` and this window's local state.
fn render_surface(
    session: &mut DesktopSession,
    key: &WindowKey,
    layout: &LayoutRects,
    local: &Entity<PopoutLocalState>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    match key.surface {
        PopoutSurface::Tree => tree::render_tree_for_target(
            session,
            layout,
            &TreeInteractionTarget::Popout(local.clone()),
            cx,
        ),
        PopoutSurface::Agent => coordinator::render_agent_surface(
            session,
            &key.target_id,
            layout.panel,
            layout.type_bump,
            cx,
        ),
        PopoutSurface::Grid => grid::render_grid_for_mission(session, &key.mission_id, layout, cx),
        PopoutSurface::Plan => plan::render_plan(session, layout, cx),
        PopoutSurface::Prs => prs::render_prs_for_target(
            session,
            layout,
            &PrInteractionTarget::Popout(local.clone()),
            cx,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_dismisses_only_popout_local_layers_in_order() {
        let mut local = PopoutLocalState {
            mission_id: "mission-live-courier".to_owned(),
            tree: TreeViewState {
                selected_agent_id: Some("agent-map-view".to_owned()),
                ..TreeViewState::default()
            },
            cache: TreeCache::default(),
            selected_pr_id: "pr-248".to_owned(),
            pr_sub_tab: PrSubTab::Changes,
            pr_diff_open: true,
        };

        assert!(local.dismiss_local_layer());
        assert!(!local.pr_diff_open);
        assert_eq!(local.pr_sub_tab, PrSubTab::Overview);
        assert_eq!(
            local.tree.selected_agent_id.as_deref(),
            Some("agent-map-view")
        );

        assert!(local.dismiss_local_layer());
        assert!(local.tree.selected_agent_id.is_none());

        assert!(!local.dismiss_local_layer());
    }

    #[test]
    fn detached_grid_nested_popout_key_carries_detached_mission_id() {
        let detached_grid_key = WindowKey {
            mission_id: "mission-live-courier".to_owned(),
            surface: PopoutSurface::Grid,
            target_id: "grid".to_owned(),
        };
        let nested = grid::grid_pane_popout_key(&detached_grid_key.mission_id, "agent-map-view");
        assert_eq!(nested.mission_id, "mission-live-courier");
        assert_eq!(nested.surface, PopoutSurface::Agent);
        assert_eq!(nested.target_id, "agent-map-view");
    }
}
