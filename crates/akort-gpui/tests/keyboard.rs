use std::sync::Arc;

use akort_client::shadow::atlas::{AGENT_CLIENT, AGENT_MAP_VIEW, AGENT_PR_WATCH, ENV_LOCAL};
use akort_client::{AkortStore, BackendMode, DeviceScope, connect};
use akort_gpui::perf::{cull, layout_tree};
use akort_gpui::session::{DensityMode, DesktopSession, MenuAnchor, PanelTab, bootstrap_store};
use akort_gpui::views::coordinator::coordinator_composer_focus_handle;
use akort_gpui::views::overlays::{MENU_H, menu_rect};
use akort_gpui::views::popout::PopoutView;
use akort_gpui::views::shell::layout_for;
use akort_gpui::views::shortcuts::{TogglePalette, register_keybindings};
use akort_gpui::views::tree::{self, TreeViewState};
use akort_gpui::{RootView, WindowKey};
use gpui::{
    AppContext as _, Entity, FocusHandle, Modifiers, TestAppContext, VisualTestContext, point, px,
    size,
};

struct Harness {
    session: Entity<DesktopSession>,
    root: Entity<RootView>,
    vcx: VisualTestContext,
}

fn open_root(cx: &mut TestAppContext) -> Harness {
    let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
    let (store, shadow, mission_id) = rt.block_on(async {
        let connected = connect(BackendMode::Shadow).await.expect("shadow connects");
        let scope = DeviceScope {
            environment_id: ENV_LOCAL.to_owned(),
            principal_id: "owner-test".to_owned(),
            device_id: "device-keyboard-test".to_owned(),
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
    let (root, vcx) = cx.add_window_view(|window, cx| RootView::new(session.clone(), window, cx));
    let vcx = vcx.clone();
    vcx.simulate_resize(size(px(1440.0), px(900.0)));
    vcx.run_until_parked();
    Harness { session, root, vcx }
}

impl Harness {
    fn palette_open(&mut self) -> bool {
        self.session
            .read_with(&self.vcx, |s, _| s.command_palette_open)
    }

    fn query(&mut self) -> String {
        self.session
            .read_with(&self.vcx, |s, _| s.command_palette_query.clone())
    }

    fn palette_focused(&mut self) -> bool {
        let handle = self
            .root
            .read_with(&self.vcx, |r, _| r.palette_focus_handle().clone());
        self.vcx.update(|window, _| handle.is_focused(window))
    }

    fn root_focused(&mut self) -> bool {
        let handle = self
            .root
            .read_with(&self.vcx, |r, _| r.root_focus_handle().clone());
        self.vcx.update(|window, _| handle.is_focused(window))
    }

    fn focused_handle(&mut self) -> Option<FocusHandle> {
        self.vcx.update(|window, cx| window.focused(cx))
    }
}

#[gpui::test]
fn ctrl_k_opens_palette_with_focus_before_any_click(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    assert!(!h.palette_open());
    assert!(h.root_focused(), "root owns focus on first paint");

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(h.palette_open());
    assert!(h.palette_focused());

    h.vcx.simulate_input("rou");
    assert_eq!(h.query(), "rou");

    h.vcx.simulate_keystrokes("escape");
    assert!(!h.palette_open());
    assert_eq!(h.query(), "");
    assert!(!h.palette_focused());
    assert!(h.root_focused(), "focus returns to the root after Escape");
}

#[gpui::test]
fn toggle_palette_action_opens_palette_with_focus(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    h.vcx.dispatch_action(TogglePalette);
    h.vcx.run_until_parked();
    assert!(h.palette_open());
    assert!(h.palette_focused());

    h.vcx.dispatch_action(TogglePalette);
    h.vcx.run_until_parked();
    assert!(!h.palette_open());
    assert!(!h.palette_focused());
}

#[gpui::test]
fn ctrl_k_from_inline_chat_opens_palette_and_escape_keeps_chat(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    h.session.update(&mut h.vcx, |s, cx| {
        assert!(s.open_agent_inline_by_id(AGENT_CLIENT, cx));
    });
    h.vcx.run_until_parked();
    h.vcx.simulate_input("draft");

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(
        h.palette_open(),
        "Ctrl+K opens the palette over inline chat"
    );
    assert!(h.palette_focused());

    h.vcx.simulate_keystrokes("escape");
    assert!(!h.palette_open());
    h.session.read_with(&h.vcx, |s, _| {
        assert!(
            s.inline_agent.is_some(),
            "Escape must not close inline chat"
        );
        assert_eq!(s.window_registry.len(), 0);
    });
}

#[gpui::test]
fn ctrl_b_and_ctrl_digits_work_without_prior_click(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    let collapsed = |h: &mut Harness| h.session.read_with(&h.vcx, |s, _| s.sidebar_collapsed);
    let tab = |h: &mut Harness| h.session.read_with(&h.vcx, |s, _| s.active_tab);

    assert!(!collapsed(&mut h));
    h.vcx.simulate_keystrokes("ctrl-b");
    assert!(collapsed(&mut h));
    h.vcx.simulate_keystrokes("ctrl-b");
    assert!(!collapsed(&mut h));

    h.vcx.simulate_keystrokes("ctrl-2");
    assert_eq!(tab(&mut h), PanelTab::Grid);
    h.vcx.simulate_keystrokes("ctrl-3");
    assert_eq!(tab(&mut h), PanelTab::Plan);
    h.vcx.simulate_keystrokes("ctrl-6");
    assert_eq!(tab(&mut h), PanelTab::Details);
    h.vcx.simulate_keystrokes("ctrl-1");
    assert_eq!(tab(&mut h), PanelTab::Tree);
}

#[gpui::test]
fn ctrl_b_toggles_drawer_in_portrait(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    h.vcx.simulate_resize(size(px(900.0), px(1200.0)));
    h.vcx.run_until_parked();

    h.vcx.simulate_keystrokes("ctrl-b");
    h.session.read_with(&h.vcx, |s, _| {
        assert!(s.drawer_open);
        assert!(
            !s.sidebar_collapsed,
            "portrait toggles the drawer, not the rail"
        );
    });
    h.vcx.simulate_keystrokes("ctrl-b");
    h.session.read_with(&h.vcx, |s, _| assert!(!s.drawer_open));
}

#[gpui::test]
fn escape_unwinds_one_layer_per_press_without_leaving_inline_chat(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    h.vcx.simulate_resize(size(px(900.0), px(1200.0)));
    h.session.update(&mut h.vcx, |s, cx| {
        assert!(s.open_agent_inline_by_id(AGENT_CLIENT, cx));
        s.set_drawer_open(true, cx);
    });
    h.vcx.run_until_parked();
    h.vcx.simulate_keystrokes("ctrl-k");
    h.session.update(&mut h.vcx, |s, cx| {
        s.open_context_menu(AGENT_CLIENT.to_owned(), (100.0, 100.0), cx);
    });
    h.vcx.run_until_parked();

    let layers = |h: &mut Harness| {
        h.session.read_with(&h.vcx, |s, _| {
            (
                s.context_menu.is_some(),
                s.command_palette_open,
                s.drawer_open,
            )
        })
    };
    assert_eq!(layers(&mut h), (true, true, true));

    h.vcx.simulate_keystrokes("escape");
    assert_eq!(layers(&mut h), (false, true, true), "context menu first");
    h.vcx.simulate_keystrokes("escape");
    assert_eq!(layers(&mut h), (false, false, true), "then the palette");
    h.vcx.simulate_keystrokes("escape");
    assert_eq!(layers(&mut h), (false, false, false), "then the drawer");

    h.vcx.simulate_keystrokes("escape");
    h.session.read_with(&h.vcx, |s, _| {
        assert!(
            s.inline_agent.is_some(),
            "inline chat survives every Escape"
        );
        assert_eq!(s.window_registry.len(), 0);
    });
}

#[gpui::test]
fn inline_composer_click_type_ctrl_k_escape_switch_tab_ctrl_k(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    let thread_id = h.session.update(&mut h.vcx, |s, cx| {
        assert!(s.open_agent_inline_by_id(AGENT_CLIENT, cx));
        s.inline_agent
            .as_ref()
            .expect("inline agent open")
            .thread_id
            .clone()
    });
    h.vcx.run_until_parked();

    let inline_input_pos = h.session.read_with(&h.vcx, |s, _| {
        let layout = layout_for(s, 1440.0, 900.0);
        point(
            px(layout.panel.x + layout.panel.w * 0.5),
            px(layout.panel.bottom() - 74.0),
        )
    });
    h.vcx.simulate_click(inline_input_pos, Modifiers::none());
    h.vcx.run_until_parked();
    assert!(
        !h.root_focused(),
        "clicking the inline composer moves focus off root"
    );
    let inline_focus = h
        .focused_handle()
        .expect("inline composer owns focus after click");

    h.vcx.simulate_input("hello");
    let draft = h
        .session
        .read_with(&h.vcx, |s, _| s.thread_draft(&thread_id));
    assert_eq!(
        draft, "hello",
        "typing into the focused inline composer updates the thread draft"
    );

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(
        h.palette_open(),
        "Ctrl+K opens palette from inline composer"
    );
    assert!(
        h.palette_focused(),
        "palette takes focus when opened over inline composer"
    );

    h.vcx.simulate_keystrokes("escape");
    assert!(!h.palette_open(), "Escape closes palette");
    assert!(!h.palette_focused());
    h.session.read_with(&h.vcx, |s, _| {
        assert!(s.inline_agent.is_some(), "Escape preserves inline chat");
    });
    assert_eq!(
        h.focused_handle(),
        Some(inline_focus),
        "Escape restores focus to the inline composer"
    );

    h.vcx.simulate_keystrokes("ctrl-2");
    h.session.read_with(&h.vcx, |s, _| {
        assert_eq!(s.active_tab, PanelTab::Grid);
        assert!(s.inline_agent.is_none());
    });
    assert!(
        h.root_focused(),
        "switching tabs out of inline chat restores root focus instead of stranding focus on an unmounted composer"
    );

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(
        h.palette_open(),
        "Ctrl+K still opens Command Palette after switching away from focused inline chat"
    );
    assert!(h.palette_focused());
}

#[gpui::test]
fn context_menu_keyboard_nav_and_occlusion(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    h.session.update(&mut h.vcx, |s, cx| {
        s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (832.0, 468.0), cx);
    });
    h.vcx.run_until_parked();

    let selected_index = |h: &mut Harness| {
        h.session.read_with(&h.vcx, |s, _| {
            s.context_menu.as_ref().map(|menu| menu.selected_index)
        })
    };
    assert_eq!(selected_index(&mut h), Some(0));

    h.vcx.simulate_keystrokes("down");
    assert_eq!(selected_index(&mut h), Some(1));
    h.vcx.simulate_keystrokes("down");
    assert_eq!(selected_index(&mut h), Some(2));
    h.vcx.simulate_keystrokes("up");
    assert_eq!(selected_index(&mut h), Some(1));

    h.vcx.simulate_keystrokes("escape");
    assert_eq!(selected_index(&mut h), None, "Escape closes context menu");

    let (pr_watch_center, layout) = h.session.read_with(&h.vcx, |s, _| {
        let layout = layout_for(s, 1440.0, 900.0);
        let metrics = tree::metrics_for_layout(&layout, s.density);
        let root_id = s
            .coordinator_agent_id()
            .expect("mission has coordinator root");
        let topo = tree::build_topology(
            &s.snapshot.agents,
            &root_id,
            s.tree_focused_subtree.as_deref(),
            s.tree_expanded_folded,
            s.selected_agent_id.as_deref(),
            layout.mode,
            s.density,
        );
        let tree_layout = layout_tree(&topo.nodes, metrics);
        let camera = tree::effective_camera(
            &TreeViewState::default(),
            &layout,
            s.density,
            tree_layout.world,
        );
        let visible = cull(
            &tree_layout,
            &camera,
            layout.panel_body.w,
            layout.panel_body.h,
        );
        let projected = tree::project_visible_cards(&tree_layout, &visible, &camera);
        let (_, rect) = projected
            .into_iter()
            .find(|(idx, _)| tree_layout.cards[*idx].id == AGENT_PR_WATCH)
            .expect("PR watch card is visible in default dense tree");
        (
            point(
                px(layout.panel_body.x + rect.x + rect.w * 0.5),
                px(layout.panel_body.y + rect.y + rect.h * 0.5),
            ),
            layout,
        )
    });

    h.session.update(&mut h.vcx, |s, cx| {
        s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (200.0, 200.0), cx);
    });
    h.vcx.run_until_parked();
    h.vcx.simulate_click(pr_watch_center, Modifiers::none());
    h.vcx.run_until_parked();
    h.session.read_with(&h.vcx, |s, _| {
        assert!(
            s.context_menu.is_none(),
            "backdrop click dismisses context menu"
        );
        assert!(
            s.inline_agent.is_none(),
            "context menu backdrop must occlude underlying PR watch Tree card"
        );
    });

    let anchor = (
        (f32::from(pr_watch_center.x) - 12.0).max(0.0),
        (f32::from(pr_watch_center.y) - 3.0).max(0.0),
    );
    let menu_bounds = menu_rect(&layout, anchor, MENU_H);
    let card_padding_hit = point(px(menu_bounds.x + 2.0), px(menu_bounds.y + 2.0));
    h.session.update(&mut h.vcx, |s, cx| {
        s.open_context_menu(AGENT_MAP_VIEW.to_owned(), anchor, cx);
    });
    h.vcx.run_until_parked();
    h.vcx.simulate_click(card_padding_hit, Modifiers::none());
    h.vcx.run_until_parked();
    h.session.read_with(&h.vcx, |s, _| {
        assert!(
            s.inline_agent.is_none(),
            "context menu surface must occlude underlying PR watch Tree card"
        );
    });

    h.vcx.simulate_keystrokes("escape");
    h.vcx.simulate_click(pr_watch_center, Modifiers::none());
    h.vcx.run_until_parked();
    h.session.read_with(&h.vcx, |s, _| {
        assert_eq!(
            s.inline_agent.as_ref().map(|t| t.agent_id.as_str()),
            Some(AGENT_PR_WATCH),
            "clicking PR watch when uncovered opens PR watch inline"
        );
    });

    h.session.update(&mut h.vcx, |s, cx| {
        s.back_to_tree(cx);
        s.open_context_menu(AGENT_MAP_VIEW.to_owned(), (200.0, 200.0), cx);
    });
    h.vcx.run_until_parked();
    assert_eq!(selected_index(&mut h), Some(0));
    h.vcx.simulate_keystrokes("enter");
    h.session.read_with(&h.vcx, |s, _| {
        assert!(s.context_menu.is_none(), "Enter closes context menu");
        assert_eq!(
            s.inline_agent.as_ref().map(|t| t.agent_id.as_str()),
            Some(AGENT_MAP_VIEW),
            "Enter executes the selected context menu action (Open inline)"
        );
    });
}

#[gpui::test]
fn coordinator_composer_focus_type_and_ctrl_k(cx: &mut TestAppContext) {
    let mut h = open_root(cx);
    let (before_draft, coord_input_pos) = h.session.read_with(&h.vcx, |s, _| {
        let layout = layout_for(s, 1440.0, 900.0);
        (
            s.composer_draft.clone(),
            point(
                px(layout.composer.x + layout.composer.w * 0.5),
                px(layout.composer.y + 18.0),
            ),
        )
    });

    h.vcx.simulate_click(coord_input_pos, Modifiers::none());
    h.vcx.run_until_parked();
    let coord_focus = h.vcx.update(|_, cx| coordinator_composer_focus_handle(cx));
    assert!(
        h.vcx.update(|window, _| coord_focus.is_focused(window)),
        "clicking Coordinator composer focuses it"
    );

    h.vcx.simulate_input("ship it");
    let after_draft = h.session.read_with(&h.vcx, |s, _| s.composer_draft.clone());
    assert_eq!(
        after_draft,
        format!("{before_draft}ship it"),
        "typing into the focused Coordinator composer updates composer_draft"
    );

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(
        h.palette_open(),
        "Ctrl+K opens Command Palette from focused Coordinator composer"
    );
    assert!(h.palette_focused());

    h.vcx.simulate_keystrokes("escape");
    assert!(!h.palette_open());
    assert!(
        h.vcx.update(|window, _| coord_focus.is_focused(window)),
        "Escape returns focus to the Coordinator composer"
    );

    h.vcx.simulate_keystrokes("ctrl-2");
    h.session
        .read_with(&h.vcx, |s, _| assert_eq!(s.active_tab, PanelTab::Grid));
    assert!(
        h.vcx.update(|window, _| coord_focus.is_focused(window)),
        "switching panel tabs in the same mission preserves Coordinator composer focus"
    );

    h.vcx.simulate_keystrokes("ctrl-k");
    assert!(h.palette_open());
    assert!(h.palette_focused());
}

#[gpui::test]
fn detached_context_menu_stays_scoped_to_originating_window(cx: &mut TestAppContext) {
    let h = open_root(cx);
    let session = h.session.clone();
    let mission_id = session.read_with(&h.vcx, |s, _| s.active_mission_id.clone());
    let (popout, popout_vcx) = cx.add_window_view(|window, cx| {
        PopoutView::new(session.clone(), WindowKey::tree(mission_id), window, cx)
    });
    let mut main_window = h.vcx;
    let mut popout_window = popout_vcx.clone();
    popout_window.simulate_resize(size(px(1100.0), px(820.0)));
    popout_window.run_until_parked();

    let main_window_id = main_window.update(|window, _| window.window_handle().window_id());
    let popout_window_id = popout_window.update(|window, _| window.window_handle().window_id());
    assert_ne!(main_window_id, popout_window_id);

    let target = session.read_with(&main_window, |s, _| {
        s.resolve_agent_target(AGENT_MAP_VIEW)
            .expect("map-view target resolves")
    });

    session.update(&mut popout_window, |s, cx| {
        s.open_context_menu_for_target_in_window(
            target.clone(),
            MenuAnchor::new(240.0, 220.0),
            Some(popout_window_id),
            cx,
        );
    });
    main_window.refresh().expect("refresh windows");
    main_window.run_until_parked();
    popout_window.run_until_parked();

    let menu_state = |vcx: &VisualTestContext| {
        session.read_with(vcx, |s, _| {
            s.context_menu
                .as_ref()
                .map(|menu| (menu.selected_index, menu.window_id))
        })
    };
    assert_eq!(menu_state(&main_window), Some((0, Some(popout_window_id))));
    assert!(
        !session.read_with(&main_window, |s, _| s.main_window_overlay_open()),
        "detached pop-out context menu must not demote main-window primary CTAs"
    );

    main_window.simulate_click(point(px(1436.0), px(883.0)), Modifiers::none());
    main_window.run_until_parked();
    assert_eq!(
        menu_state(&main_window),
        Some((0, Some(popout_window_id))),
        "main window must not render a backdrop for a pop-out context menu"
    );

    main_window.simulate_keystrokes("down");
    assert_eq!(
        menu_state(&main_window),
        Some((0, Some(popout_window_id))),
        "Down in main window must not drive a detached pop-out context menu"
    );
    main_window.simulate_keystrokes("escape");
    assert_eq!(
        menu_state(&main_window),
        Some((0, Some(popout_window_id))),
        "Escape in main window must not dismiss a detached pop-out context menu"
    );

    main_window.simulate_keystrokes("ctrl-k");
    assert!(session.read_with(&main_window, |s, _| s.command_palette_open));
    main_window.simulate_keystrokes("escape");
    assert!(
        !session.read_with(&main_window, |s, _| s.command_palette_open),
        "Escape in main window still unwinds its own Command Palette"
    );
    assert_eq!(
        menu_state(&main_window),
        Some((0, Some(popout_window_id))),
        "unwinding main-window palette must preserve the detached pop-out context menu"
    );

    popout_window.simulate_keystrokes("down");
    assert_eq!(
        menu_state(&popout_window),
        Some((1, Some(popout_window_id))),
        "Down in pop-out window advances its own context menu"
    );
    popout_window.simulate_keystrokes("escape");
    assert_eq!(
        menu_state(&popout_window),
        None,
        "Escape in pop-out window dismisses its own context menu"
    );

    session.update(&mut main_window, |s, cx| {
        s.open_context_menu_for_target_in_window(
            target,
            MenuAnchor::new(240.0, 220.0),
            Some(main_window_id),
            cx,
        );
    });
    main_window.refresh().expect("refresh windows");
    main_window.run_until_parked();
    popout_window.run_until_parked();
    assert_eq!(menu_state(&main_window), Some((0, Some(main_window_id))));

    popout_window.simulate_click(point(px(120.0), px(20.0)), Modifiers::none());
    popout_window.run_until_parked();
    assert_eq!(
        menu_state(&popout_window),
        Some((0, Some(main_window_id))),
        "pop-out window must not render a backdrop for a main-window context menu"
    );

    popout_window.simulate_keystrokes("down");
    assert_eq!(
        menu_state(&popout_window),
        Some((0, Some(main_window_id))),
        "Down in pop-out window must not drive a main-window context menu"
    );
    popout_window.simulate_keystrokes("escape");
    assert_eq!(
        menu_state(&popout_window),
        Some((0, Some(main_window_id))),
        "Escape in pop-out window must not dismiss a main-window context menu"
    );

    main_window.simulate_keystrokes("down");
    assert_eq!(
        menu_state(&main_window),
        Some((1, Some(main_window_id))),
        "Down in main window advances its own context menu"
    );
    main_window.simulate_keystrokes("escape");
    assert_eq!(
        menu_state(&main_window),
        None,
        "Escape in main window dismisses its own context menu"
    );

    main_window.simulate_keystrokes("ctrl-k");
    assert!(session.read_with(&main_window, |s, _| s.command_palette_open));
    popout
        .read_with(&popout_window, |view, _| view.local_state().clone())
        .update(&mut popout_window, |local, _| {
            local.tree.selected_agent_id = Some(AGENT_MAP_VIEW.to_owned());
        });
    main_window.refresh().expect("refresh windows");
    main_window.run_until_parked();
    popout_window.run_until_parked();

    popout_window.simulate_keystrokes("escape");
    assert!(
        session.read_with(&main_window, |s, _| s.command_palette_open),
        "Escape in pop-out window must not dismiss main-window Command Palette"
    );
    let popout_selection = popout.read_with(&popout_window, |view, cx| {
        view.local_state().read(cx).tree.selected_agent_id.clone()
    });
    assert_eq!(
        popout_selection, None,
        "Escape in pop-out window still dismisses pop-out local selection"
    );

    main_window.simulate_keystrokes("escape");
    assert!(
        !session.read_with(&main_window, |s, _| s.command_palette_open),
        "Escape in main window dismisses Command Palette"
    );

    // Closing a detached pop-out window while its context menu is open clears that menu cleanly.
    let target_again = session.read_with(&main_window, |s, _| {
        s.resolve_agent_target(AGENT_MAP_VIEW)
            .expect("map-view target resolves")
    });
    session.update(&mut popout_window, |s, cx| {
        s.open_context_menu_for_target_in_window(
            target_again,
            MenuAnchor::new(240.0, 220.0),
            Some(popout_window_id),
            cx,
        );
    });
    assert_eq!(
        menu_state(&main_window),
        Some((0, Some(popout_window_id))),
        "detached menu opened before closing pop-out"
    );
    popout_window.update(|window, _| window.remove_window());
    main_window.run_until_parked();
    assert_eq!(
        menu_state(&main_window),
        None,
        "closing a detached pop-out clears any context menu owned by that window"
    );
}
