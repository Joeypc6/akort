//! High-performance 120fps left-to-right Agent Tree: culled canvas, LOD cards, zero-reflow L4 tray, cached minimap and outline mode.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ClickEvent, Context, Entity, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, PathBuilder, Pixels, Point, ScrollDelta, ScrollEvent,
    SharedString, StatefulInteractiveElement, Styled, Window, WindowId, canvas, div, fill, outline,
    point, prelude::FluentBuilder as _, px, relative, size,
};
use parking_lot::Mutex;

use akort_client::shadow::atlas::{
    AGENT_ANDROID_TESTS, AGENT_CLIENT, AGENT_COORDINATOR, AGENT_EVENTS, AGENT_IOS_TESTS,
    AGENT_LOCATION_STREAM, AGENT_MAP_VIEW, AGENT_OFFLINE_SUITE, AGENT_PR_WATCH, AGENT_QUALITY,
    AGENT_REPLAY_TESTS, AGENT_ROUTE_REPLAY,
};

pub mod hover;
pub use hover::{
    CLOSE_GRACE_MS, HoverTracker, HoverTrayState, OPEN_ANIM_MS, TRAY_HEIGHT_PX, ease_out_cubic,
};

use crate::components;
use crate::layout::{LayoutMode, LayoutRects, Rect};
use crate::perf::{
    Camera, Lod, MINIMAP_BUCKETS_MAX, MinimapCache, TreeLayout, TreeMetrics, TreeNodeInput,
    VisibleSet, cull, edge_curve, layout_tree, lod_for_zoom, rect_outline,
};
use crate::session::{
    AgentAction, AgentTarget, DensityMode, DesktopSession, MenuAnchor, OperationalStopKind,
    is_watcher_paused, operational_stop_kind,
};
use crate::theme::{self, AgentState, Token};
use crate::v1;
use crate::views::popout::PopoutLocalState;
use crate::views::{local, placed};

pub const DOT_PITCH: f32 = 20.0;
pub const TRAY_H: f32 = hover::TRAY_HEIGHT_PX;
pub const MORE_BUTTON_W: f32 = 22.0;
pub const TRAY_MIN_ZOOM: f32 = 0.6;
pub const TRAY_FULL_ZOOM: f32 = 1.0;
pub const DECK_OFFSETS: [f32; 2] = [4.0, 8.0];
pub const COMPACT_OUTLINE_WIDTH: f32 = 540.0;
const MINIMAP_MARGIN: f32 = 12.0;
const MINIMAP_PAD: f32 = 8.0;
const ZOOM_STEP: f32 = 1.25;
const ZOOM_MIN: f32 = 0.1;
const ZOOM_MAX: f32 = 4.0;
const MAX_VISIBLE_LAPTOP: usize = 8;
const MAX_VISIBLE_WIDE: usize = 12;
const FOLD_THRESHOLD: usize = 16;

static TREE_CACHE: LazyLock<Mutex<TreeCache>> = LazyLock::new(|| Mutex::new(TreeCache::default()));

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrayGeometry {
    pub rect: Rect,
    pub flipped_above: bool,
    pub compact: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayActionKind {
    Open,
    Split,
    Todos,
    Focus,
    Logs,
    Pause,
    Resume,
    Kill,
    Stop,
    StopSubtree,
    More,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayAction {
    pub kind: TrayActionKind,
    pub label: &'static str,
    pub icon: Option<&'static str>,
    pub danger: bool,
    pub separator_before: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeStyle {
    pub color: Token,
    pub width: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeNavDir {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeTopology {
    pub nodes: Vec<TreeNodeInput>,
    pub folded_deck_counts: HashMap<String, usize>,
    pub total_agents: usize,
}

/// Camera, selection, hover and fold state owned by one tree surface.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeViewState {
    pub zoom: f32,
    pub pan: (f32, f32),
    pub camera_custom: bool,
    pub outline_mode: bool,
    pub focused_subtree: Option<String>,
    pub expanded_folded: bool,
    pub selected_agent_id: Option<String>,
    pub hovered_agent_id: Option<String>,
}

impl Default for TreeViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: (0.0, 0.0),
            camera_custom: false,
            outline_mode: false,
            focused_subtree: None,
            expanded_folded: false,
            selected_agent_id: None,
            hovered_agent_id: None,
        }
    }
}

impl TreeViewState {
    fn from_session(session: &DesktopSession) -> Self {
        Self {
            zoom: session.tree_zoom,
            pan: session.tree_pan,
            camera_custom: session.tree_camera_custom,
            outline_mode: session.tree_outline_mode,
            focused_subtree: session.tree_focused_subtree.clone(),
            expanded_folded: session.tree_expanded_folded,
            selected_agent_id: session.selected_agent_id.clone(),
            hovered_agent_id: session.hovered_agent_id.clone(),
        }
    }

    fn write_to_session(self, session: &mut DesktopSession) {
        session.tree_zoom = self.zoom;
        session.tree_pan = self.pan;
        session.tree_camera_custom = self.camera_custom;
        session.tree_outline_mode = self.outline_mode;
        session.tree_focused_subtree = self.focused_subtree;
        session.tree_expanded_folded = self.expanded_folded;
        session.selected_agent_id = self.selected_agent_id;
        session.hovered_agent_id = self.hovered_agent_id;
    }

    pub fn reset_camera(&mut self) {
        self.pan = (0.0, 0.0);
        self.zoom = 1.0;
        self.camera_custom = false;
    }
}

/// Which window's state a tree's handlers read and mutate; a pop-out never touches the main window's fields.
#[derive(Clone)]
pub enum TreeInteractionTarget {
    MainWindow,
    Popout(Entity<PopoutLocalState>),
}

impl TreeInteractionTarget {
    pub fn view(&self, session: &DesktopSession, cx: &App) -> TreeViewState {
        match self {
            Self::MainWindow => TreeViewState::from_session(session),
            Self::Popout(local) => local.read(cx).tree.clone(),
        }
    }

    pub fn mission_id(&self, session: &DesktopSession, cx: &App) -> String {
        match self {
            Self::MainWindow => session.active_mission_id.clone(),
            Self::Popout(local) => local.read(cx).mission_id.clone(),
        }
    }

    /// Applies `f` to this target's state and notifies only its owner when something changed.
    pub fn update(
        &self,
        session: &mut DesktopSession,
        cx: &mut Context<DesktopSession>,
        f: impl FnOnce(&mut TreeViewState),
    ) {
        match self {
            Self::MainWindow => {
                let before = TreeViewState::from_session(session);
                let mut next = before.clone();
                f(&mut next);
                if next != before {
                    if next.selected_agent_id != before.selected_agent_id
                        && session.context_menu.is_some()
                    {
                        let open_windows: Vec<WindowId> =
                            cx.windows().into_iter().map(|w| w.window_id()).collect();
                        let main_win_id = cx
                            .default_global::<hover::TreeWindowRegistry>()
                            .resolve_window_id(
                                hover::TreeSurfaceId::MainWindow,
                                session,
                                &open_windows,
                            );
                        if session
                            .context_menu
                            .as_ref()
                            .is_some_and(|menu| menu.matches_window(main_win_id, true))
                        {
                            session.context_menu = None;
                        }
                    }
                    next.write_to_session(session);
                    cx.notify();
                }
            }
            Self::Popout(local) => local.update(cx, |local, cx| {
                let before = local.tree.clone();
                f(&mut local.tree);
                if local.tree != before {
                    cx.notify();
                }
            }),
        }
    }

    fn is_popout(&self) -> bool {
        matches!(self, Self::Popout(_))
    }

    fn sync_cache(
        &self,
        cx: &mut App,
        sync: impl FnOnce(&mut TreeCache),
    ) -> (
        Arc<TreeLayout>,
        Arc<HashMap<String, usize>>,
        Arc<MinimapCache>,
    ) {
        let read = |cache: &mut TreeCache| {
            sync(cache);
            (
                Arc::clone(&cache.layout),
                Arc::clone(&cache.folded_deck_counts),
                Arc::clone(&cache.minimap),
            )
        };
        match self {
            Self::MainWindow => read(&mut TREE_CACHE.lock()),
            Self::Popout(local) => local.update(cx, |local, _| read(&mut local.cache)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct TopologyKey {
    mission_id: String,
    focused_subtree: Option<String>,
    expanded_folded: bool,
    metrics: TreeMetrics,
    mode: LayoutMode,
    density: DensityMode,
    snapshot_revision: u64,
    topology_hash: u64,
}

#[derive(Debug)]
pub struct TreeCache {
    key: Option<TopologyKey>,
    pub topology_revision: u64,
    pub state_revision: u64,
    state_hash: u64,
    pub layout: Arc<TreeLayout>,
    pub folded_deck_counts: Arc<HashMap<String, usize>>,
    pub total_agents: usize,
    pub minimap: Arc<MinimapCache>,
}

impl Default for TreeCache {
    fn default() -> Self {
        Self {
            key: None,
            topology_revision: 0,
            state_revision: 0,
            state_hash: 0,
            layout: Arc::new(layout_tree(&[], TreeMetrics::DENSE)),
            folded_deck_counts: Arc::new(HashMap::new()),
            total_agents: 0,
            minimap: Arc::new(MinimapCache::default()),
        }
    }
}

impl TreeCache {
    /// Syncs layout and minimap only when topology or agent states change; camera and hover are O(1) no-ops.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_from_snapshot(
        &mut self,
        mission_id: &str,
        root_id: &str,
        agents: &BTreeMap<String, v1::Agent>,
        snapshot_revision: u64,
        focused_subtree: Option<&str>,
        expanded_folded: bool,
        selected_id: Option<&str>,
        mode: LayoutMode,
        density: DensityMode,
        metrics: TreeMetrics,
    ) {
        if let Some(key) = &self.key
            && key.mission_id == mission_id
            && key.snapshot_revision == snapshot_revision
            && key.focused_subtree.as_deref() == focused_subtree
            && key.expanded_folded == expanded_folded
            && key.metrics == metrics
            && key.mode == mode
            && key.density == density
            && selected_id.is_none_or(|id| self.layout.card(id).is_some() || expanded_folded)
        {
            return;
        }

        let topo = build_topology(
            agents,
            root_id,
            focused_subtree,
            expanded_folded,
            selected_id,
            mode,
            density,
        );
        let topo_hash = hash_topology(&topo.nodes, &topo.folded_deck_counts, metrics);
        let state_hash = hash_states(&topo.nodes);
        let topology_changed = self.key.as_ref().is_none_or(|k| {
            k.topology_hash != topo_hash
                || k.metrics != metrics
                || k.expanded_folded != expanded_folded
                || k.focused_subtree.as_deref() != focused_subtree
                || k.mission_id != mission_id
        });
        let state_changed = self.state_hash != state_hash;

        if topology_changed {
            self.topology_revision += 1;
            if state_changed || self.state_revision == 0 {
                self.state_revision += 1;
            }
            self.layout = Arc::new(layout_tree(&topo.nodes, metrics));
            self.folded_deck_counts = Arc::new(topo.folded_deck_counts);
            self.total_agents = topo.total_agents;
            self.state_hash = state_hash;
            Arc::make_mut(&mut self.minimap).sync(
                &self.layout,
                self.topology_revision,
                self.state_revision,
            );
        } else if state_changed {
            self.state_revision += 1;
            let layout_mut = Arc::make_mut(&mut self.layout);
            if layout_mut.cards.len() == topo.nodes.len()
                && layout_mut
                    .cards
                    .iter()
                    .zip(&topo.nodes)
                    .all(|(c, n)| c.id == n.id)
            {
                for (card, node) in layout_mut.cards.iter_mut().zip(&topo.nodes) {
                    card.state = node.state;
                }
            } else {
                let states: HashMap<&str, AgentState> = topo
                    .nodes
                    .iter()
                    .map(|n| (n.id.as_str(), n.state))
                    .collect();
                for card in &mut layout_mut.cards {
                    if let Some(&state) = states.get(card.id.as_str()) {
                        card.state = state;
                    }
                }
            }
            self.state_hash = state_hash;
            Arc::make_mut(&mut self.minimap).sync(
                &self.layout,
                self.topology_revision,
                self.state_revision,
            );
        }

        self.key = Some(TopologyKey {
            mission_id: mission_id.to_owned(),
            focused_subtree: focused_subtree.map(str::to_owned),
            expanded_folded,
            metrics,
            mode,
            density,
            snapshot_revision,
            topology_hash: topo_hash,
        });
    }
}

pub fn metrics_for_layout(layout: &LayoutRects, density: DensityMode) -> TreeMetrics {
    match layout.mode {
        LayoutMode::Portrait => TreeMetrics::PORTRAIT,
        LayoutMode::Wide => TreeMetrics::WIDE,
        LayoutMode::Laptop | LayoutMode::Expanded => match density {
            DensityMode::Guided => TreeMetrics::GUIDED,
            DensityMode::Dense => TreeMetrics::DENSE,
        },
    }
}

pub fn minimap_size(layout: &LayoutRects) -> (f32, f32) {
    match layout.mode {
        LayoutMode::Wide => (206.0, 150.0),
        LayoutMode::Portrait => (160.0, 100.0),
        LayoutMode::Laptop | LayoutMode::Expanded => (156.0, 116.0),
    }
}

pub fn minimap_rect(viewport: Rect, layout: &LayoutRects) -> Rect {
    let (w, h) = minimap_size(layout);
    Rect::new(
        (viewport.w - w - MINIMAP_MARGIN).max(MINIMAP_MARGIN),
        (viewport.h - h - MINIMAP_MARGIN).max(MINIMAP_MARGIN),
        w,
        h,
    )
}

pub fn use_outline_mode(outline_toggle: bool, layout: &LayoutRects) -> bool {
    outline_toggle || layout.panel_body.w < COMPACT_OUTLINE_WIDTH
}

pub fn board_inset(layout: &LayoutRects, density: DensityMode) -> (f32, f32) {
    match layout.mode {
        LayoutMode::Wide => (81.0, 32.0),
        LayoutMode::Portrait => (36.0, 28.0),
        LayoutMode::Laptop | LayoutMode::Expanded => match density {
            DensityMode::Dense => (10.0, 24.0),
            DensityMode::Guided => (24.0, 32.0),
        },
    }
}

pub fn camera_for_view(view: &TreeViewState, layout: &LayoutRects, density: DensityMode) -> Camera {
    let (ix, iy) = board_inset(layout, density);
    Camera {
        pan: (view.pan.0 - ix, view.pan.1 - iy),
        zoom: view.zoom.clamp(ZOOM_MIN, ZOOM_MAX),
    }
}

pub fn auto_fit_camera(world: Rect, layout: &LayoutRects, density: DensityMode) -> Camera {
    let padding = match layout.mode {
        LayoutMode::Wide => 48.0,
        LayoutMode::Portrait => 20.0,
        LayoutMode::Laptop | LayoutMode::Expanded => match density {
            DensityMode::Dense => 10.0,
            DensityMode::Guided => 24.0,
        },
    };
    fit_camera(world, layout.panel_body.w, layout.panel_body.h, padding)
}

pub fn effective_camera(
    view: &TreeViewState,
    layout: &LayoutRects,
    density: DensityMode,
    world: Rect,
) -> Camera {
    let is_default_camera =
        !view.camera_custom && view.pan == (0.0, 0.0) && (view.zoom - 1.0).abs() < 1e-4;
    if is_default_camera {
        auto_fit_camera(world, layout, density)
    } else {
        camera_for_view(view, layout, density)
    }
}

pub fn write_camera(
    view: &mut TreeViewState,
    layout: &LayoutRects,
    density: DensityMode,
    camera: Camera,
) {
    let (ix, iy) = board_inset(layout, density);
    view.pan = (camera.pan.0 + ix, camera.pan.1 + iy);
    view.zoom = camera.zoom.clamp(ZOOM_MIN, ZOOM_MAX);
    view.camera_custom = true;
}

fn clear_window_hover_for_interaction(window_id: WindowId, cx: &mut App) {
    let registry = cx.default_global::<hover::TreeWindowRegistry>();
    let slot = registry.slot_mut(window_id);
    slot.hover.clear_for_interaction();
    slot.frame_scheduled_gen = None;
    slot.menu_was_open_for_active = false;
}

/// Pans or zooms one target's camera from its current effective camera.
fn move_camera(
    target: &TreeInteractionTarget,
    session: &mut DesktopSession,
    layout: &LayoutRects,
    world: Rect,
    window_id: WindowId,
    cx: &mut Context<DesktopSession>,
    f: impl FnOnce(&mut Camera),
) {
    clear_window_hover_for_interaction(window_id, cx);
    let density = session.density;
    target.update(session, cx, |view| {
        view.hovered_agent_id = None;
        let mut cam = effective_camera(view, layout, density, world);
        f(&mut cam);
        write_camera(view, layout, density, cam);
    });
}

pub fn fit_camera(world: Rect, viewport_w: f32, viewport_h: f32, padding: f32) -> Camera {
    if world.w <= 0.0 || world.h <= 0.0 || viewport_w <= 0.0 || viewport_h <= 0.0 {
        return Camera::default();
    }
    let avail_w = (viewport_w - padding * 2.0).max(64.0);
    let avail_h = (viewport_h - padding * 2.0).max(64.0);
    let zoom = (avail_w / world.w).min(avail_h / world.h).clamp(0.25, 1.0);
    let screen_w = world.w * zoom;
    let screen_h = world.h * zoom;
    let margin_x = (viewport_w - screen_w) / 2.0;
    let margin_y = (viewport_h - screen_h) / 2.0;
    Camera {
        pan: (world.x - margin_x / zoom, world.y - margin_y / zoom),
        zoom,
    }
}

/// Computes the screen-space L4 tray rect attached to a projected card with 0px gap, flipping above at viewport bottom.
pub fn tray_geometry(card_screen: Rect, viewport_h: f32, zoom: f32) -> Option<TrayGeometry> {
    if zoom < TRAY_MIN_ZOOM {
        return None;
    }
    let y_below = card_screen.bottom();
    let (y, flipped_above) = if y_below + TRAY_H <= viewport_h {
        (y_below, false)
    } else {
        ((card_screen.y - TRAY_H).max(0.0), true)
    };
    let compact = zoom < TRAY_FULL_ZOOM || card_screen.w < 200.0;
    Some(TrayGeometry {
        rect: Rect::new(card_screen.x, y, card_screen.w, TRAY_H),
        flipped_above,
        compact,
    })
}

pub fn more_button_menu_anchor(layout: &LayoutRects, geom: TrayGeometry) -> MenuAnchor {
    let tray_pad_x = if geom.compact { 4.0 } else { 6.0 };
    let border_inset = 1.0;
    let button_left_x =
        layout.panel_body.x + geom.rect.right() - border_inset - tray_pad_x - MORE_BUTTON_W;
    let anchor_y = if geom.flipped_above {
        layout.panel_body.y + geom.rect.y - 4.0
    } else {
        layout.panel_body.y + geom.rect.bottom() + 4.0
    };
    MenuAnchor::new(button_left_x.round(), anchor_y.round())
}

pub fn tray_actions_for_stop_kind_and_watcher(
    stop_kind: OperationalStopKind,
    watcher_paused: bool,
) -> Vec<TrayAction> {
    let act = |kind, label, icon, danger, separator_before| TrayAction {
        kind,
        label,
        icon,
        danger,
        separator_before,
    };
    let stop_action = match stop_kind {
        OperationalStopKind::Watcher if watcher_paused => {
            act(TrayActionKind::Resume, "Resume", Some("play"), false, false)
        }
        OperationalStopKind::Watcher => {
            act(TrayActionKind::Pause, "Pause", Some("pause"), false, false)
        }
        OperationalStopKind::Subtree => act(
            TrayActionKind::StopSubtree,
            "Stop subtree",
            None,
            true,
            false,
        ),
        OperationalStopKind::SingleAgent => act(TrayActionKind::Stop, "Stop", None, true, false),
    };
    vec![
        act(TrayActionKind::Open, "Open", None, false, false),
        stop_action,
        act(TrayActionKind::More, "⋯", Some("ellipsis"), false, true),
    ]
}

pub fn tray_actions_for_stop_kind(stop_kind: OperationalStopKind) -> Vec<TrayAction> {
    tray_actions_for_stop_kind_and_watcher(stop_kind, false)
}

pub fn tray_actions_for_agent(agent: &v1::Agent) -> Vec<TrayAction> {
    tray_actions_for_stop_kind_and_watcher(
        operational_stop_kind(Some(agent)),
        is_watcher_paused(agent),
    )
}

pub fn tray_actions(role_key: &str, state: AgentState, _compact: bool) -> Vec<TrayAction> {
    let stop_kind = if role_key == "watcher" {
        OperationalStopKind::Watcher
    } else if role_key == "lead" || role_key == "coordinator" {
        OperationalStopKind::Subtree
    } else {
        OperationalStopKind::SingleAgent
    };
    let watcher_paused = stop_kind == OperationalStopKind::Watcher
        && matches!(state, AgentState::Queued | AgentState::Stopped);
    tray_actions_for_stop_kind_and_watcher(stop_kind, watcher_paused)
}

pub fn edge_style(child_state: AgentState, on_active_path: bool) -> EdgeStyle {
    if on_active_path || child_state == AgentState::NeedsYou {
        EdgeStyle {
            color: theme::ACCENT,
            width: 2.0,
        }
    } else if child_state == AgentState::Running {
        EdgeStyle {
            color: AgentState::Running.color(),
            width: 1.5,
        }
    } else if child_state == AgentState::Done {
        EdgeStyle {
            color: AgentState::Done.color(),
            width: 1.5,
        }
    } else {
        EdgeStyle {
            color: theme::EDGE_IDLE,
            width: 2.0,
        }
    }
}

/// Projects culled cards into viewport-local screen rects; depends strictly on layout and camera, never hover.
pub fn project_visible_cards(
    layout: &TreeLayout,
    visible: &VisibleSet,
    camera: &Camera,
) -> Vec<(usize, Rect)> {
    visible
        .cards
        .iter()
        .map(|&idx| {
            let r = layout.cards[idx].rect;
            let (sx, sy) = camera.world_to_screen((r.x, r.y));
            (idx, Rect::new(sx, sy, r.w * camera.zoom, r.h * camera.zoom))
        })
        .collect()
}

pub fn deck_backing_rects(card_screen: Rect, zoom: f32) -> [Rect; 2] {
    [
        Rect::new(
            card_screen.x + DECK_OFFSETS[1] * zoom,
            card_screen.y + DECK_OFFSETS[1] * zoom,
            card_screen.w,
            card_screen.h,
        ),
        Rect::new(
            card_screen.x + DECK_OFFSETS[0] * zoom,
            card_screen.y + DECK_OFFSETS[0] * zoom,
            card_screen.w,
            card_screen.h,
        ),
    ]
}

pub fn navigate_tree(
    layout: &TreeLayout,
    current_id: Option<&str>,
    dir: TreeNavDir,
    outline_mode: bool,
) -> Option<String> {
    if layout.cards.is_empty() {
        return None;
    }
    let Some(current_id) = current_id else {
        return Some(layout.cards[0].id.clone());
    };
    let Some(current_idx) = layout.cards.iter().position(|c| c.id == current_id) else {
        return Some(layout.cards[0].id.clone());
    };
    if outline_mode && matches!(dir, TreeNavDir::Up | TreeNavDir::Down) {
        let order = preorder_indices(layout);
        let pos = order.iter().position(|&i| i == current_idx)?;
        let next_pos = match dir {
            TreeNavDir::Up => pos.saturating_sub(1),
            TreeNavDir::Down => (pos + 1).min(order.len() - 1),
            _ => pos,
        };
        return Some(layout.cards[order[next_pos]].id.clone());
    }
    match dir {
        TreeNavDir::Left => layout.cards[current_idx]
            .parent
            .map(|p| layout.cards[p].id.clone())
            .or_else(|| Some(current_id.to_owned())),
        TreeNavDir::Right => {
            let mut children: Vec<usize> = layout
                .cards
                .iter()
                .enumerate()
                .filter(|(_, c)| c.parent == Some(current_idx))
                .map(|(i, _)| i)
                .collect();
            children.sort_by(|a, b| layout.cards[*a].rect.y.total_cmp(&layout.cards[*b].rect.y));
            children
                .first()
                .map(|&c| layout.cards[c].id.clone())
                .or_else(|| Some(current_id.to_owned()))
        }
        TreeNavDir::Up | TreeNavDir::Down => {
            let parent = layout.cards[current_idx].parent;
            let depth = layout.cards[current_idx].depth;
            let mut peers: Vec<usize> = layout
                .cards
                .iter()
                .enumerate()
                .filter(|(_, c)| c.parent == parent)
                .map(|(i, _)| i)
                .collect();
            if peers.len() <= 1 {
                peers = layout
                    .cards
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.depth == depth)
                    .map(|(i, _)| i)
                    .collect();
            }
            peers.sort_by(|a, b| layout.cards[*a].rect.y.total_cmp(&layout.cards[*b].rect.y));
            let pos = peers.iter().position(|&i| i == current_idx)?;
            let next_pos = match dir {
                TreeNavDir::Up => pos.saturating_sub(1),
                TreeNavDir::Down => (pos + 1).min(peers.len() - 1),
                _ => pos,
            };
            Some(layout.cards[peers[next_pos]].id.clone())
        }
    }
}

pub fn build_topology(
    agents: &BTreeMap<String, v1::Agent>,
    root_id: &str,
    focused_subtree: Option<&str>,
    expanded_folded: bool,
    selected_id: Option<&str>,
    mode: LayoutMode,
    density: DensityMode,
) -> TreeTopology {
    let Some(effective_root) = focused_subtree
        .and_then(|id| agents.get_key_value(id).map(|(k, _)| k.as_str()))
        .or_else(|| agents.get_key_value(root_id).map(|(k, _)| k.as_str()))
    else {
        return TreeTopology {
            nodes: Vec::new(),
            folded_deck_counts: HashMap::new(),
            total_agents: 0,
        };
    };

    let mut children_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, agent) in agents {
        if let Some(parent) = agent.parent_id.as_deref()
            && agents.contains_key(parent)
        {
            children_map.entry(parent).or_default().push(id.as_str());
        }
    }
    for kids in children_map.values_mut() {
        kids.sort_by_key(|id| agent_sort_key(id, &agents[*id]));
    }

    let mut reachable: Vec<&str> = Vec::new();
    let mut visited: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    queue.push_back(effective_root);
    visited.insert(effective_root);
    while let Some(id) = queue.pop_front() {
        reachable.push(id);
        if let Some(kids) = children_map.get(id) {
            for &kid in kids {
                if visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }

    let total_agents = reachable.len();
    let mut visible_ids: HashSet<&str> = HashSet::new();
    let curated =
        (!expanded_folded && focused_subtree.is_none() && effective_root == AGENT_COORDINATOR)
            .then(|| curated_atlas_ids(agents, &children_map, mode, density))
            .flatten()
            .filter(|ids| {
                ids.iter().all(|id| visited.contains(id.as_str()))
                    && selected_id
                        .is_none_or(|sel| !visited.contains(sel) || ids.iter().any(|id| id == sel))
            });

    let mut fold = true;
    if let Some(ids) = curated {
        fold = !is_guided_board(mode, density);
        for id in &ids {
            if let Some((key, _)) = agents.get_key_value(id.as_str()) {
                insert_with_ancestors(agents, &visited, &mut visible_ids, effective_root, key);
            }
        }
    } else if expanded_folded || total_agents <= FOLD_THRESHOLD {
        visible_ids.extend(reachable.iter().copied());
    } else {
        let cap = match mode {
            LayoutMode::Wide => MAX_VISIBLE_WIDE,
            _ => MAX_VISIBLE_LAPTOP,
        };
        insert_with_ancestors(
            agents,
            &visited,
            &mut visible_ids,
            effective_root,
            effective_root,
        );
        for &id in &reachable {
            let state = DesktopSession::agent_state(&agents[id]).unwrap_or(AgentState::Waiting);
            if matches!(state, AgentState::NeedsYou | AgentState::Failed) {
                insert_with_ancestors(agents, &visited, &mut visible_ids, effective_root, id);
            }
        }
        if let Some(sel) =
            selected_id.and_then(|s| agents.get_key_value(s).map(|(k, _)| k.as_str()))
        {
            insert_with_ancestors(agents, &visited, &mut visible_ids, effective_root, sel);
        }
        for &id in &reachable {
            if visible_ids.len() >= cap {
                break;
            }
            if id.starts_with("agent-w") {
                continue;
            }
            insert_with_ancestors(agents, &visited, &mut visible_ids, effective_root, id);
        }
    }

    let folded_deck_counts = if fold {
        fold_into_nearest_visible(agents, &reachable, &visible_ids)
    } else {
        HashMap::new()
    };

    let mut nodes = Vec::with_capacity(visible_ids.len());
    for (order, &id) in reachable.iter().enumerate() {
        if !visible_ids.contains(id) {
            continue;
        }
        let agent = &agents[id];
        let parent_id = if id == effective_root {
            None
        } else {
            agent
                .parent_id
                .as_deref()
                .filter(|p| visible_ids.contains(p))
                .map(str::to_owned)
        };
        nodes.push(TreeNodeInput {
            id: id.to_owned(),
            parent_id,
            order: order as u64,
            state: DesktopSession::agent_state(agent).unwrap_or(AgentState::Waiting),
        });
    }

    TreeTopology {
        nodes,
        folded_deck_counts,
        total_agents,
    }
}

/// Guided boards apply only on laptop-class layouts; Wide and Portrait always show the full curated board.
fn is_guided_board(mode: LayoutMode, density: DensityMode) -> bool {
    density == DensityMode::Guided && mode != LayoutMode::Wide && mode != LayoutMode::Portrait
}

/// Agents the Atlas boards show; edges and states always come from each agent's own record.
fn curated_atlas_ids(
    agents: &BTreeMap<String, v1::Agent>,
    children_map: &HashMap<&str, Vec<&str>>,
    mode: LayoutMode,
    density: DensityMode,
) -> Option<Vec<String>> {
    const DENSE_IDS: [&str; 8] = [
        AGENT_COORDINATOR,
        AGENT_LOCATION_STREAM,
        AGENT_CLIENT,
        AGENT_PR_WATCH,
        AGENT_EVENTS,
        AGENT_MAP_VIEW,
        AGENT_REPLAY_TESTS,
        AGENT_ROUTE_REPLAY,
    ];
    const WIDE_EXTRA_IDS: [&str; 4] = [
        AGENT_QUALITY,
        AGENT_OFFLINE_SUITE,
        AGENT_ANDROID_TESTS,
        AGENT_IOS_TESTS,
    ];
    if is_guided_board(mode, density) {
        let ids = guided_focus_ids_from(agents, children_map, AGENT_COORDINATOR);
        return (!ids.is_empty()).then_some(ids);
    }
    let mut ids: Vec<String> = DENSE_IDS.map(str::to_owned).to_vec();
    if mode == LayoutMode::Wide {
        ids.extend(WIDE_EXTRA_IDS.map(str::to_owned));
    }
    Some(ids)
}

/// Guided focus: the root plus up to two direct children, attention first, then running, then done.
pub fn guided_focus_ids(agents: &BTreeMap<String, v1::Agent>, root_id: &str) -> Vec<String> {
    let mut children_map: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, agent) in agents {
        if let Some(parent) = agent.parent_id.as_deref() {
            children_map.entry(parent).or_default().push(id.as_str());
        }
    }
    for kids in children_map.values_mut() {
        kids.sort_by_key(|id| agent_sort_key(id, &agents[*id]));
    }
    guided_focus_ids_from(agents, &children_map, root_id)
}

fn guided_focus_ids_from(
    agents: &BTreeMap<String, v1::Agent>,
    children_map: &HashMap<&str, Vec<&str>>,
    root_id: &str,
) -> Vec<String> {
    const GUIDED_CHILDREN: usize = 2;
    if !agents.contains_key(root_id) {
        return Vec::new();
    }
    let rank = |id: &str| match DesktopSession::agent_state(&agents[id]) {
        Some(AgentState::NeedsYou | AgentState::Failed) => 0,
        Some(AgentState::Running) => 1,
        Some(AgentState::Done) => 2,
        _ => 3,
    };
    let mut kids: Vec<&str> = children_map.get(root_id).cloned().unwrap_or_default();
    kids.retain(|id| rank(id) < 3);
    kids.sort_by_key(|id| rank(id));
    std::iter::once(root_id)
        .chain(kids.into_iter().take(GUIDED_CHILDREN))
        .map(str::to_owned)
        .collect()
}

/// Attributes every hidden agent to its nearest visible ancestor so each deck counts only its own descendants.
fn fold_into_nearest_visible(
    agents: &BTreeMap<String, v1::Agent>,
    reachable: &[&str],
    visible_ids: &HashSet<&str>,
) -> HashMap<String, usize> {
    let mut host_of: HashMap<&str, &str> = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for &id in reachable {
        if visible_ids.contains(id) {
            continue;
        }
        let Some(parent) = agents[id].parent_id.as_deref() else {
            continue;
        };
        let host = if visible_ids.contains(parent) {
            Some(parent)
        } else {
            host_of.get(parent).copied()
        };
        if let Some(host) = host {
            host_of.insert(id, host);
            *counts.entry(host.to_owned()).or_default() += 1;
        }
    }
    counts
}

fn insert_with_ancestors<'a>(
    agents: &'a BTreeMap<String, v1::Agent>,
    visited: &HashSet<&'a str>,
    visible_ids: &mut HashSet<&'a str>,
    effective_root: &str,
    target: &'a str,
) {
    let mut cur = Some(target);
    while let Some(id) = cur {
        if !visited.contains(id) {
            break;
        }
        visible_ids.insert(id);
        if id == effective_root {
            break;
        }
        cur = agents.get(id).and_then(|a| a.parent_id.as_deref());
    }
}

fn agent_sort_key<'a>(id: &'a str, agent: &'a v1::Agent) -> (u8, u8, &'a str) {
    let generated_worker = u8::from(id.starts_with("agent-w"));
    let named_rank = match id {
        "agent-coordinator" => 0,
        "agent-location-stream" => 1,
        "agent-client" => 2,
        "agent-pr-watch" => 3,
        "agent-events" => 4,
        "agent-map-view" => 5,
        "agent-replay-tests" => 6,
        "agent-route-replay" => 7,
        "agent-quality" => 8,
        "agent-geo-fence" => 9,
        "agent-tile-cache" => 10,
        "agent-ping-schema" => 11,
        "agent-offline-suite" => 12,
        "agent-android-tests" => 13,
        "agent-ios-tests" => 14,
        _ => match DesktopSession::agent_state(agent).unwrap_or(AgentState::Waiting) {
            AgentState::NeedsYou | AgentState::Failed => 20,
            AgentState::Running => 21,
            AgentState::Waiting => 22,
            AgentState::Queued => 23,
            AgentState::Done => 24,
            AgentState::Stopped => 25,
        },
    };
    (generated_worker, named_rank, id)
}

fn hash_topology(
    nodes: &[TreeNodeInput],
    folded_counts: &HashMap<String, usize>,
    metrics: TreeMetrics,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    metrics.card_w.to_bits().hash(&mut h);
    metrics.card_h.to_bits().hash(&mut h);
    metrics.column_pitch.to_bits().hash(&mut h);
    metrics.sibling_pitch.to_bits().hash(&mut h);
    nodes.len().hash(&mut h);
    for n in nodes {
        n.id.hash(&mut h);
        n.parent_id.hash(&mut h);
        n.order.hash(&mut h);
    }
    let mut folded: Vec<(&String, &usize)> = folded_counts.iter().collect();
    folded.sort_by_key(|(k, _)| *k);
    folded.hash(&mut h);
    h.finish()
}

fn hash_states(nodes: &[TreeNodeInput]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for n in nodes {
        n.id.hash(&mut h);
        n.state.index().hash(&mut h);
    }
    h.finish()
}

fn preorder_indices(layout: &TreeLayout) -> Vec<usize> {
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); layout.cards.len()];
    let mut roots = Vec::new();
    for (idx, card) in layout.cards.iter().enumerate() {
        match card.parent {
            Some(p) => kids[p].push(idx),
            None => roots.push(idx),
        }
    }
    for list in &mut kids {
        list.sort_by(|a, b| layout.cards[*a].rect.y.total_cmp(&layout.cards[*b].rect.y));
    }
    roots.sort_by(|a, b| layout.cards[*a].rect.y.total_cmp(&layout.cards[*b].rect.y));
    let mut out = Vec::with_capacity(layout.cards.len());
    let mut stack: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(idx) = stack.pop() {
        out.push(idx);
        for &child in kids[idx].iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn active_ancestry(layout: &TreeLayout, target_id: Option<&str>) -> HashSet<usize> {
    let mut set = HashSet::new();
    let Some(target) = target_id.and_then(|id| layout.cards.iter().position(|c| c.id == id)) else {
        return set;
    };
    let mut cur = Some(target);
    while let Some(idx) = cur {
        set.insert(idx);
        cur = layout.cards[idx].parent;
    }
    set
}

struct AgentDisplay {
    title: String,
    summary: String,
    stage_chip: String,
    metric: String,
    progress: f32,
}

fn agent_display(
    agent_id: &str,
    agent: &v1::Agent,
    state: AgentState,
    session: &DesktopSession,
) -> AgentDisplay {
    let open_request = session
        .snapshot
        .requests
        .values()
        .find(|req| req.source_id == agent_id && req.resolution.is_none());

    let title = agent.title.clone();

    let summary = if let Some(req) = open_request {
        match &req.body {
            Some(v1::owner_request::Body::Decision(_)) if agent_id == "agent-location-stream" => {
                "Pick refresh interval".to_owned()
            }
            Some(v1::owner_request::Body::Decision(d)) => d.question.clone(),
            Some(v1::owner_request::Body::Approval(a)) => a.summary.clone(),
            _ => "Awaiting owner input".to_owned(),
        }
    } else {
        match agent_id {
            "agent-coordinator" => "Barrier · wave 03".to_owned(),
            "agent-location-stream" => "Pick refresh interval".to_owned(),
            "agent-client" => "Waiting on Map view".to_owned(),
            "agent-map-view" => "Hold last known point".to_owned(),
            "agent-events" => "Backfill on reconnect".to_owned(),
            "agent-pr-watch" => "Watch 3 PRs · every 30m".to_owned(),
            "agent-replay-tests" => "Queued on Studio pool".to_owned(),
            "agent-route-replay" => "Handed off to Root".to_owned(),
            "agent-quality" => "Cross-platform test matrix".to_owned(),
            "agent-offline-suite" => "30s outage replay".to_owned(),
            "agent-android-tests" => "Passed 48/48 checks".to_owned(),
            "agent-ios-tests" => "Running replay suite".to_owned(),
            _ => match state {
                AgentState::Running => "Executing active task".to_owned(),
                AgentState::Waiting => "Waiting on children".to_owned(),
                AgentState::NeedsYou => "Decision required".to_owned(),
                AgentState::Queued => "Queued for slot".to_owned(),
                AgentState::Done => "Completed checks".to_owned(),
                AgentState::Failed => "Execution failed".to_owned(),
                AgentState::Stopped => "Stopped by operator".to_owned(),
            },
        }
    };

    let stage_chip = match agent_id {
        "agent-location-stream" => "Spec 2/3".to_owned(),
        "agent-pr-watch" => "Watch".to_owned(),
        "agent-route-replay" => "Verify 4/4".to_owned(),
        "agent-quality" | "agent-offline-suite" | "agent-ios-tests" => "Verify 2/3".to_owned(),
        "agent-android-tests" => "Verify 4/4".to_owned(),
        _ => match agent.role_key.as_str() {
            "watcher" => "Watch".to_owned(),
            "reviewer" => "Review 2/2".to_owned(),
            _ => match state {
                AgentState::Done => "Build 4/4".to_owned(),
                AgentState::Queued => "Build 0/4".to_owned(),
                _ => "Build 3/4".to_owned(),
            },
        },
    };

    let metric = match agent_id {
        "agent-coordinator" => "128k · 42m".to_owned(),
        "agent-location-stream" => "27m".to_owned(),
        "agent-client" => "18k · 3 cmds".to_owned(),
        "agent-map-view" => "8k · 2 cmds".to_owned(),
        "agent-events" => "14k · $0.24".to_owned(),
        "agent-pr-watch" => "next 18m".to_owned(),
        "agent-replay-tests" => "iOS".to_owned(),
        "agent-route-replay" => session
            .snapshot
            .prs
            .get(&session.selected_pr_id)
            .map_or_else(|| "b21a4dc".to_owned(), |pr| pr.head_sha.clone()),
        "agent-quality" => "Studio".to_owned(),
        "agent-offline-suite" => "12k · 1 cmd".to_owned(),
        "agent-android-tests" => "2m 18s".to_owned(),
        "agent-ios-tests" => "1 cmd".to_owned(),
        _ => format!("{}k · {}", 4 + (agent_id.len() % 19), agent.role_key),
    };

    let progress = match state {
        AgentState::Done => 1.0,
        AgentState::Running => 0.72,
        AgentState::Waiting => 0.66,
        AgentState::NeedsYou => 0.58,
        AgentState::Queued => 0.12,
        AgentState::Failed => 0.45,
        AgentState::Stopped => 0.35,
    };

    AgentDisplay {
        title,
        summary,
        stage_chip,
        metric,
        progress,
    }
}

fn wave_status_label(session: &DesktopSession, root_id: &str, wide: bool) -> String {
    let latest = session
        .snapshot
        .waves
        .values()
        .filter(|w| root_id.is_empty() || w.parent_id == root_id)
        .max_by_key(|w| w.generation);
    match latest {
        Some(w) if wide => {
            let barrier = if w.wake_receipt.is_some() {
                "Barrier met"
            } else {
                "Barrier armed"
            };
            format!(
                "Wave {:02} · {}/{} leads done · {barrier}",
                w.generation, w.finished_count, w.required_count
            )
        }
        Some(w) => {
            let barrier = if w.wake_receipt.is_some() {
                "Barrier met"
            } else {
                "Barrier"
            };
            format!(
                "Wave {:02} · {}/{} · {barrier}",
                w.generation, w.finished_count, w.required_count
            )
        }
        None => "Wave 01 · Ready".to_owned(),
    }
}

fn machine_badge_label(session: &DesktopSession) -> String {
    let mut labels: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for agent in session.snapshot.agents.values() {
        let env_id = agent.execution_environment_id.as_str();
        if env_id.is_empty() || !seen.insert(env_id) {
            continue;
        }
        let short = match env_id {
            "env-local" => "Local".to_owned(),
            other => session
                .snapshot
                .environments
                .get(other)
                .map_or_else(|| other.to_owned(), |e| e.name.clone()),
        };
        if !labels.contains(&short) {
            labels.push(short);
        }
    }
    if labels.is_empty() {
        "Local".to_owned()
    } else {
        labels.sort_by_key(|l| if l == "Local" { 0 } else { 1 });
        labels.join(" + ")
    }
}

/// Fills `layout.panel` for the main window (36px L1 toolbar + L0 canvas or keyboard-navigable outline).
pub fn render_tree(
    session: &DesktopSession,
    layout: &LayoutRects,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    render_tree_for_target(session, layout, &TreeInteractionTarget::MainWindow, cx)
}

/// Shared tree surface whose camera, selection, hover and fold state belong to `target` alone.
pub fn render_tree_for_target(
    session: &DesktopSession,
    layout: &LayoutRects,
    target: &TreeInteractionTarget,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    hover::ensure_observers_installed(&cx.entity(), cx);
    let view = target.view(session, cx);
    let mission_id = target.mission_id(session, cx);
    let metrics = metrics_for_layout(layout, session.density);
    let root_id = session
        .snapshot
        .missions
        .get(&mission_id)
        .map(|m| m.root_id.clone())
        .unwrap_or_default();
    let (tree_layout, folded_counts, minimap_snapshot) = target.sync_cache(cx, |cache| {
        cache.sync_from_snapshot(
            &mission_id,
            &root_id,
            &session.snapshot.agents,
            session.snapshot.revision,
            view.focused_subtree.as_deref(),
            view.expanded_folded,
            view.selected_agent_id.as_deref(),
            layout.mode,
            session.density,
            metrics,
        );
    });

    let guided_board = is_guided_board(layout.mode, session.density)
        && !view.expanded_folded
        && view.focused_subtree.is_none();
    let ctx = TreeCtx {
        target: target.clone(),
        view,
        mission_id,
        root_id,
    };
    let outline_active = use_outline_mode(ctx.view.outline_mode, layout);
    let toolbar_rect = local(layout.panel_toolbar, layout.panel);
    let body_rect = local(layout.panel_body, layout.panel);

    let surface_id = hover::TreeSurfaceId::from_target(target);
    let open_windows: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
    let (window_id, hover_active_agent, hover_progress) = {
        let registry = cx.default_global::<hover::TreeWindowRegistry>();
        let window_id = registry.resolve_window_id(surface_id, session, &open_windows);
        let slot = registry.slot_mut(window_id);
        let mission_changed = slot.last_mission_id != ctx.mission_id
            || (!target.is_popout() && slot.last_mission_switch_seq != session.mission_switch_seq);
        if mission_changed {
            slot.reset_for_context_change();
            slot.last_mission_id = ctx.mission_id.clone();
            slot.last_mission_switch_seq = session.mission_switch_seq;
        }
        if outline_active {
            if slot.hover.active_agent.is_some() || slot.hover.is_animating() {
                slot.reset_hover_only();
            }
        } else {
            if !target.is_popout() && !slot.hover.interacted {
                let seeded = session
                    .capture_hover_agent
                    .as_deref()
                    .or(session.capture_menu_agent.as_deref())
                    .or(ctx.view.hovered_agent_id.as_deref());
                if let Some(id) = seeded
                    && (slot.hover.active_agent.as_deref() != Some(id) || slot.hover.progress < 1.0)
                {
                    slot.hover.seed_open(id);
                }
            }
            let is_main_window = !target.is_popout();
            let active_id = slot.hover.active_agent.clone();
            let menu_open_for_active = active_id.as_deref().is_some_and(|id| {
                session.context_menu.as_ref().is_some_and(|menu| {
                    menu.agent_id == id && menu.matches_window(window_id, is_main_window)
                })
            });
            if slot.menu_was_open_for_active
                && !menu_open_for_active
                && slot.hover.interacted
                && !slot.hover.pointer_in_card
                && !slot.hover.pointer_in_tray
                && !slot.hover.is_animating()
                && slot.hover.pending_close_gen.is_none()
            {
                slot.hover.start_close(Instant::now());
            }
            slot.menu_was_open_for_active = menu_open_for_active;
        }
        (
            window_id,
            slot.hover.active_agent.clone(),
            slot.hover.progress,
        )
    };

    let scope_label = if guided_board {
        format!("{} agents · Guided", tree_layout.cards.len())
    } else {
        wave_status_label(session, &ctx.root_id, layout.panel.w >= 900.0)
    };
    let toolbar = render_toolbar(session, &ctx, layout, outline_active, scope_label, cx);
    let body = if outline_active {
        render_outline(session, &ctx, layout, &tree_layout, &folded_counts, cx)
    } else {
        render_canvas(
            session,
            &ctx,
            layout,
            body_rect,
            window_id,
            hover_active_agent,
            hover_progress,
            &tree_layout,
            &folded_counts,
            minimap_snapshot,
            cx,
        )
    };

    let nav_layout = Arc::clone(&tree_layout);
    let nav_target = ctx.target.clone();
    let nav_mission = ctx.mission_id.clone();
    let nav_is_popout = ctx.target.is_popout();
    div()
        .id("tree-panel-root")
        .relative()
        .size_full()
        .bg(theme::BG)
        .on_key_down(cx.listener(move |s, event: &KeyDownEvent, window, cx| {
            if s.context_menu.as_ref().is_some_and(|menu| {
                menu.matches_window(window.window_handle().window_id(), !nav_is_popout)
            }) {
                return;
            }
            let selected = nav_target.view(s, cx).selected_agent_id;
            let dir = match event.keystroke.key.as_str() {
                "up" => Some(TreeNavDir::Up),
                "down" => Some(TreeNavDir::Down),
                "left" => Some(TreeNavDir::Left),
                "right" => Some(TreeNavDir::Right),
                "enter" => {
                    if let Some(agent_id) = selected {
                        open_tree_agent_inline(
                            s,
                            &nav_target,
                            &nav_mission,
                            &agent_id,
                            window.window_handle().window_id(),
                            cx,
                        );
                    }
                    return;
                }
                _ => None,
            };
            if let Some(dir) = dir
                && let Some(next_id) =
                    navigate_tree(&nav_layout, selected.as_deref(), dir, outline_active)
            {
                nav_target.update(s, cx, |v| v.selected_agent_id = Some(next_id));
            }
        }))
        .child(placed(toolbar_rect).child(toolbar))
        .child(placed(body_rect).child(body))
        .into_any_element()
}

/// Per-render inputs every tree handler needs: whose state it is and which mission it shows.
struct TreeCtx {
    target: TreeInteractionTarget,
    view: TreeViewState,
    mission_id: String,
    root_id: String,
}

fn resolve_tree_agent_target(
    session: &DesktopSession,
    mission_id: &str,
    agent_id: &str,
) -> Option<AgentTarget> {
    if let Some(mut target) = session.resolve_agent_target(agent_id) {
        if target.mission_id.is_empty() && !mission_id.is_empty() {
            target.mission_id = mission_id.to_owned();
        }
        return Some(target);
    }
    session.agent(agent_id).map(|agent| AgentTarget {
        mission_id: mission_id.to_owned(),
        agent_id: agent_id.to_owned(),
        thread_id: agent.thread_id.clone(),
    })
}

fn open_tree_agent_inline(
    session: &mut DesktopSession,
    target: &TreeInteractionTarget,
    mission_id: &str,
    agent_id: &str,
    window_id: WindowId,
    cx: &mut Context<DesktopSession>,
) {
    clear_window_hover_for_interaction(window_id, cx);
    target.update(session, cx, |v| {
        v.selected_agent_id = Some(agent_id.to_owned());
        v.hovered_agent_id = None;
    });
    if let Some(agent_target) = resolve_tree_agent_target(session, mission_id, agent_id) {
        session.open_agent_inline(agent_target, cx);
    }
}

fn open_tree_context_menu(
    session: &mut DesktopSession,
    mission_id: &str,
    agent_id: &str,
    anchor: MenuAnchor,
    window_id: Option<WindowId>,
    cx: &mut Context<DesktopSession>,
) {
    if let Some(agent_target) = resolve_tree_agent_target(session, mission_id, agent_id) {
        session.open_context_menu_for_target_in_window(agent_target, anchor, window_id, cx);
    } else {
        session.open_context_menu_in_window(agent_id.to_owned(), anchor.as_tuple(), window_id, cx);
    }
}

fn handle_surface_hover(
    session: &mut DesktopSession,
    target: &TreeInteractionTarget,
    agent_id: &str,
    is_card: bool,
    is_hovered: bool,
    window: &mut Window,
    cx: &mut Context<DesktopSession>,
) {
    let window_id = window.window_handle().window_id();
    let surface_id = hover::TreeSurfaceId::from_target(target);
    let is_main_window = !target.is_popout();
    let context_menu_open = session.context_menu.as_ref().is_some_and(|menu| {
        menu.agent_id == agent_id && menu.matches_window(window_id, is_main_window)
    });
    let now = Instant::now();
    let (active, grace_token, should_animate) = {
        let registry = cx.default_global::<hover::TreeWindowRegistry>();
        registry.bind_surface(surface_id, window_id);
        let slot = registry.slot_mut(window_id);
        let token = if is_hovered {
            if is_card {
                slot.hover.enter_card(agent_id, now);
            } else {
                slot.hover.enter_tray(agent_id, now);
            }
            None
        } else if is_card {
            slot.hover.leave_card(agent_id, context_menu_open, now)
        } else {
            slot.hover.leave_tray(agent_id, context_menu_open, now)
        };
        (
            slot.hover.active_agent.clone(),
            token,
            slot.hover.is_animating(),
        )
    };

    target.update(session, cx, |v| v.hovered_agent_id = active);

    if should_animate {
        let session_entity = cx.entity();
        hover::schedule_frame_if_animating(session_entity, target.clone(), window, window_id, cx);
    }

    if let Some(token) = grace_token {
        let target_for_timer = target.clone();
        cx.spawn_in(window, async move |weak_session, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(hover::CLOSE_GRACE_MS))
                .await;
            let _ = cx.update(|window, cx| {
                let _ = weak_session.update(cx, |s, cx| {
                    let menu_open = s.context_menu.as_ref().is_some_and(|m| {
                        m.agent_id == token.agent_id
                            && m.matches_window(window_id, !target_for_timer.is_popout())
                    });
                    let (fired, active, animating) = {
                        let registry = cx.default_global::<hover::TreeWindowRegistry>();
                        let slot = registry.slot_mut(window_id);
                        let fired = slot.hover.fire_grace_timer(
                            &token.agent_id,
                            token.generation,
                            menu_open,
                            Instant::now(),
                        );
                        (
                            fired,
                            slot.hover.active_agent.clone(),
                            slot.hover.is_animating(),
                        )
                    };
                    if fired {
                        target_for_timer.update(s, cx, |v| v.hovered_agent_id = active);
                        if animating {
                            let session_entity = cx.entity();
                            hover::schedule_frame_if_animating(
                                session_entity,
                                target_for_timer.clone(),
                                window,
                                window_id,
                                cx,
                            );
                        }
                    }
                });
            });
        })
        .detach();
    }
}

fn role_badge(role_key: &str, tile_px: f32, icon_px: f32) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(tile_px))
        .rounded(px(5.0))
        .bg(theme::TILE)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(components::icon(
            theme::role_icon_name(role_key),
            icon_px,
            theme::BODY,
        ))
}

fn render_toolbar(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    outline_active: bool,
    scope_label: String,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let focused_active = ctx.view.focused_subtree.is_some();

    let segmented_btn =
        |id: &'static str, icon_name: &'static str, label: &'static str, active: bool| {
            let fg = if active { theme::INK } else { theme::MUTED };
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .h_full()
                .px(px(6.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .whitespace_nowrap()
                .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
                .bg(if active { theme::RAISED } else { theme::PANEL })
                .text_color(fg)
                .child(components::icon(icon_name, 12.0, fg))
                .child(label)
        };
    let canvas_target = ctx.target.clone();
    let outline_target = ctx.target.clone();
    let segmented = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(24.0))
        .p(px(2.0))
        .rounded(px(6.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .child(
            segmented_btn("tree-mode-canvas", "network", "Canvas", !outline_active).on_click(
                cx.listener(move |s, _: &ClickEvent, window, cx| {
                    clear_window_hover_for_interaction(window.window_handle().window_id(), cx);
                    canvas_target.update(s, cx, |v| {
                        v.hovered_agent_id = None;
                        v.outline_mode = false;
                    });
                }),
            ),
        )
        .child(
            segmented_btn(
                "tree-mode-outline",
                "list-ordered",
                "Outline",
                outline_active,
            )
            .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                clear_window_hover_for_interaction(window.window_handle().window_id(), cx);
                outline_target.update(s, cx, |v| {
                    v.hovered_agent_id = None;
                    v.outline_mode = true;
                });
            })),
        );

    let focus_target = ctx.target.clone();
    let focus_root = ctx.root_id.clone();
    let focus_btn = toolbar_btn(
        "tree-focus-subtree",
        "focus",
        "Focus subtree",
        focused_active,
        bump,
    )
    .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
        clear_window_hover_for_interaction(window.window_handle().window_id(), cx);
        let fallback = s
            .snapshot
            .agents
            .values()
            .find(|a| a.parent_id.as_deref() == Some(focus_root.as_str()))
            .and_then(|a| a.r#ref.as_ref())
            .map(|r| r.id.clone());
        focus_target.update(s, cx, |v| {
            v.hovered_agent_id = None;
            v.focused_subtree = match v.focused_subtree {
                Some(_) => None,
                None => v.selected_agent_id.clone().or(fallback),
            };
            v.reset_camera();
        });
    }));

    let fit_target = ctx.target.clone();
    let fit_btn = toolbar_btn("tree-fit", "scan", "Fit", false, bump).on_click(cx.listener(
        move |s, _: &ClickEvent, window, cx| {
            clear_window_hover_for_interaction(window.window_handle().window_id(), cx);
            fit_target.update(s, cx, |v| {
                v.hovered_agent_id = None;
                v.reset_camera();
            });
        },
    ));

    let scope_chip = div()
        .flex()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .h(px(22.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .bg(theme::PANEL)
        .border_1()
        .border_color(theme::LINE)
        .child(
            components::mono(theme::size::MONO_COUNTER + bump, theme::MUTED, scope_label)
                .truncate(),
        );

    let machine_badge = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(22.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::CARD_EDGE)
        .whitespace_nowrap()
        .child(components::mono(
            theme::size::MONO_COUNTER + bump,
            theme::BODY,
            machine_badge_label(session),
        ));

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .size_full()
        .px(px(8.0))
        .gap(px(6.0))
        .bg(theme::NAV)
        .border_b_1()
        .border_color(theme::HAIRLINE)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .child(segmented)
                .child(focus_btn)
                .child(fit_btn),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .flex_row()
                .items_center()
                .justify_end()
                .min_w_0()
                .gap(px(6.0))
                .overflow_hidden()
                .child(scope_chip)
                .child(machine_badge),
        )
        .into_any_element()
}

fn toolbar_btn(
    id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    active: bool,
    bump: f32,
) -> gpui::Stateful<gpui::Div> {
    let fg = if active { theme::INK } else { theme::BODY };
    div()
        .id(id)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .h(px(24.0))
        .px(px(6.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .whitespace_nowrap()
        .border_1()
        .bg(if active { theme::TINT } else { theme::PANEL })
        .border_color(if active {
            theme::PRIMARY
        } else {
            theme::CARD_EDGE
        })
        .text_size(theme::type_px(theme::size::CHROME_SMALL, bump))
        .text_color(fg)
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .child(components::icon(icon_name, 12.0, fg))
        .child(label)
}

struct ForegroundCard {
    agent_id: String,
    state: AgentState,
    screen_rect: Rect,
    attached_tray: Option<TrayGeometry>,
    selected: bool,
    folded: usize,
    progress: f32,
}

#[allow(clippy::too_many_arguments)]
fn render_canvas(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    body_rect: Rect,
    window_id: WindowId,
    hover_active_agent: Option<String>,
    hover_progress: f32,
    tree_layout: &TreeLayout,
    folded_counts: &HashMap<String, usize>,
    minimap: Arc<MinimapCache>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let view = &ctx.view;
    let camera = effective_camera(view, layout, session.density, tree_layout.world);
    let visible = cull(tree_layout, &camera, body_rect.w, body_rect.h);
    let lod = lod_for_zoom(camera.zoom);
    let active_target = hover_active_agent
        .as_deref()
        .or(view.selected_agent_id.as_deref());
    let ancestry = active_ancestry(tree_layout, active_target);
    let projected = project_visible_cards(tree_layout, &visible, &camera);

    let bg_edges: Vec<([(f32, f32); 4], EdgeStyle)> = visible
        .edges
        .iter()
        .map(|&(p_idx, c_idx)| {
            let a = camera.world_to_screen(tree_layout.cards[p_idx].right_mid());
            let b = camera.world_to_screen(tree_layout.cards[c_idx].left_mid());
            let curve = edge_curve(a, b);
            let on_path = ancestry.contains(&p_idx) && ancestry.contains(&c_idx);
            let style = edge_style(tree_layout.cards[c_idx].state, on_path);
            (curve, style)
        })
        .collect();

    let dot_camera = camera;
    let prepaint_session = cx.entity();
    let prepaint_target = ctx.target.clone();
    let backdrop = canvas(
        move |_, window, cx| {
            let actual_win_id = window.window_handle().window_id();
            let surface = hover::TreeSurfaceId::from_target(&prepaint_target);
            let animating = {
                let registry = cx.default_global::<hover::TreeWindowRegistry>();
                registry.bind_surface(surface, actual_win_id);
                registry.slot_mut(actual_win_id).hover.is_animating()
            };
            if animating {
                hover::schedule_frame_if_animating(
                    prepaint_session.clone(),
                    prepaint_target.clone(),
                    window,
                    actual_win_id,
                    cx,
                );
            }
        },
        move |bounds, (), window, _| {
            paint_dot_grid(bounds, dot_camera, window);
            paint_edges(bounds, &bg_edges, window);
        },
    )
    .size_full();

    let panel_origin = (layout.panel_body.x, layout.panel_body.y);
    let mut card_layer = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    let mut foreground_card: Option<ForegroundCard> = None;
    for (idx, screen_rect) in projected {
        let card = &tree_layout.cards[idx];
        let folded = folded_counts.get(&card.id).copied().unwrap_or(0);
        if folded > 0 {
            for backing in deck_backing_rects(screen_rect, camera.zoom) {
                card_layer = card_layer.child(
                    placed(backing)
                        .rounded(px(8.0 * camera.zoom.clamp(0.5, 1.0)))
                        .bg(theme::PANEL)
                        .border_1()
                        .border_color(theme::LINE),
                );
            }
        }
        let selected = view.selected_agent_id.as_deref() == Some(card.id.as_str());
        let is_active_hover = hover_active_agent.as_deref() == Some(card.id.as_str());
        let attached_tray = tray_geometry(screen_rect, body_rect.h, camera.zoom);

        if !ctx.target.is_popout()
            && session.capture_menu_agent.as_deref() == Some(card.id.as_str())
            && let Some(geom) = attached_tray
        {
            let anchor = more_button_menu_anchor(layout, geom);
            let seed_window_id = cx
                .windows()
                .into_iter()
                .map(|w| w.window_id())
                .find(|&id| id == window_id);
            let needs_seed = {
                let registry = cx.default_global::<hover::TreeWindowRegistry>();
                let slot = registry.slot_mut(window_id);
                if !slot.hover.interacted
                    && slot.seeded_menu_agent.as_deref() != Some(card.id.as_str())
                {
                    let menu_needs_anchor = match &session.context_menu {
                        None => true,
                        Some(m) => {
                            m.agent_id == card.id
                                && m.matches_window(window_id, true)
                                && (m.window_id != seed_window_id
                                    || (m.position.0 - anchor.x).abs() > 0.5
                                    || (m.position.1 - anchor.y).abs() > 0.5)
                        }
                    };
                    if menu_needs_anchor {
                        slot.seeded_menu_agent = Some(card.id.clone());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if needs_seed {
                let session_weak = cx.weak_entity();
                let menu_agent_id = card.id.clone();
                let menu_mission = ctx.mission_id.clone();
                cx.defer(move |cx| {
                    session_weak
                        .update(cx, |s, cx| {
                            if let Some(target) =
                                resolve_tree_agent_target(s, &menu_mission, &menu_agent_id)
                            {
                                s.open_context_menu_for_target_in_window(
                                    target,
                                    anchor,
                                    seed_window_id,
                                    cx,
                                );
                            }
                        })
                        .ok();
                });
            }
        }

        if is_active_hover {
            foreground_card = Some(ForegroundCard {
                agent_id: card.id.clone(),
                state: card.state,
                screen_rect,
                attached_tray,
                selected,
                folded,
                progress: hover_progress,
            });
            continue;
        }
        card_layer = card_layer.child(render_standalone_card(
            session,
            ctx,
            layout,
            &card.id,
            card.state,
            screen_rect,
            CardFlags {
                lod,
                selected,
                hovered: false,
                folded_count: folded,
            },
            cx,
        ));
    }

    let foreground_el = foreground_card.map(|fg| {
        let flags = CardFlags {
            lod,
            selected: fg.selected,
            hovered: true,
            folded_count: fg.folded,
        };
        if fg.progress > 0.0
            && let Some(geom) = fg.attached_tray
        {
            render_unified_hover_card(
                session,
                ctx,
                layout,
                &fg.agent_id,
                fg.state,
                fg.screen_rect,
                geom,
                fg.progress,
                flags,
                cx,
            )
        } else {
            render_standalone_card(
                session,
                ctx,
                layout,
                &fg.agent_id,
                fg.state,
                fg.screen_rect,
                flags,
                cx,
            )
        }
    });

    let show_minimap = body_rect.h >= 120.0 && body_rect.w >= 260.0;
    let mm_rect = minimap_rect(body_rect, layout);
    let minimap_el =
        show_minimap.then(|| render_minimap(ctx, layout, body_rect, mm_rect, minimap, camera, cx));
    let zoom_controls = render_zoom_controls(ctx, layout, body_rect, tree_layout.world, camera, cx);

    let layout_scroll = *layout;
    let layout_down = *layout;
    let layout_move = *layout;
    let world_scroll = tree_layout.world;
    let world_down = tree_layout.world;
    let scroll_target = ctx.target.clone();
    let down_target = ctx.target.clone();
    let move_target = ctx.target.clone();

    let mut stage = div()
        .id("tree-canvas-stage")
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(theme::BG)
        .on_scroll(cx.listener(move |s, event: &ScrollEvent, window, cx| {
            let (dx, dy) = match event.delta {
                ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                ScrollDelta::Lines(l) => (l.x * 24.0, l.y * 24.0),
            };
            let local_cursor = (
                f32::from(event.position.x) - panel_origin.0,
                f32::from(event.position.y) - panel_origin.1,
            );
            let pan = event.modifiers.shift || dx.abs() > dy.abs();
            move_camera(
                &scroll_target,
                s,
                &layout_scroll,
                world_scroll,
                window.window_handle().window_id(),
                cx,
                |cam| {
                    if pan {
                        cam.pan.0 -= dx / cam.zoom;
                        cam.pan.1 -= dy / cam.zoom;
                    } else if dy.abs() > f32::EPSILON {
                        let factor = (1.0 + dy * 0.0025).clamp(0.8, 1.25);
                        cam.zoom_at(local_cursor, cam.zoom * factor);
                    }
                },
            );
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                let win_id = window.window_handle().window_id();
                clear_window_hover_for_interaction(win_id, cx);
                let density = s.density;
                let mut start_camera = Camera::default();
                down_target.update(s, cx, |v| {
                    v.hovered_agent_id = None;
                    start_camera = effective_camera(v, &layout_down, density, world_down);
                });
                cx.default_global::<hover::TreeWindowRegistry>()
                    .slot_mut(win_id)
                    .drag = hover::DragState::Canvas {
                    start_mouse: (f32::from(event.position.x), f32::from(event.position.y)),
                    start_camera,
                };
            }),
        )
        .on_mouse_move(cx.listener(move |s, event: &MouseMoveEvent, window, cx| {
            if !event.dragging() {
                return;
            }
            let win_id = window.window_handle().window_id();
            let state = cx
                .default_global::<hover::TreeWindowRegistry>()
                .slot_mut(win_id)
                .drag;
            if let hover::DragState::Canvas {
                start_mouse,
                start_camera,
            } = state
            {
                clear_window_hover_for_interaction(win_id, cx);
                let zoom = start_camera.zoom.clamp(ZOOM_MIN, ZOOM_MAX);
                let dx = f32::from(event.position.x) - start_mouse.0;
                let dy = f32::from(event.position.y) - start_mouse.1;
                let cam = Camera {
                    pan: (
                        start_camera.pan.0 - dx / zoom,
                        start_camera.pan.1 - dy / zoom,
                    ),
                    zoom,
                };
                let density = s.density;
                move_target.update(s, cx, |v| {
                    v.hovered_agent_id = None;
                    write_camera(v, &layout_move, density, cam);
                });
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|_, _: &MouseUpEvent, window, cx| {
                let win_id = window.window_handle().window_id();
                cx.default_global::<hover::TreeWindowRegistry>()
                    .slot_mut(win_id)
                    .drag = hover::DragState::None;
            }),
        )
        .child(backdrop)
        .child(card_layer);

    if let Some(fg) = foreground_el {
        stage = stage.child(fg);
    }

    stage = stage.child(zoom_controls);
    if let Some(minimap_el) = minimap_el {
        stage = stage.child(minimap_el);
    }

    stage.into_any_element()
}

fn paint_dot_grid(bounds: Bounds<Pixels>, camera: Camera, window: &mut Window) {
    let step = (DOT_PITCH * camera.zoom).max(DOT_PITCH);
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let ox = (-camera.pan.0 * camera.zoom).rem_euclid(step);
    let oy = (-camera.pan.1 * camera.zoom).rem_euclid(step);
    let dot_size = size(px(1.5), px(1.5));
    let mut y = oy;
    while y < h {
        let mut x = ox;
        while x < w {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                    dot_size,
                ),
                theme::DOTS,
            ));
            x += step;
        }
        y += step;
    }
}

fn paint_edges(
    bounds: Bounds<Pixels>,
    edges: &[([(f32, f32); 4], EdgeStyle)],
    window: &mut Window,
) {
    if edges.is_empty() {
        return;
    }
    let mut buckets: Vec<(Token, f32, PathBuilder)> = Vec::with_capacity(4);
    let origin = bounds.origin;
    let to_pt = |p: (f32, f32)| point(origin.x + px(p.0), origin.y + px(p.1));

    for &(curve, style) in edges {
        let builder = if let Some(entry) = buckets
            .iter_mut()
            .find(|(c, w, _)| *c == style.color && (*w - style.width).abs() < 0.01)
        {
            &mut entry.2
        } else {
            buckets.push((
                style.color,
                style.width,
                PathBuilder::stroke(px(style.width)),
            ));
            &mut buckets.last_mut().expect("just pushed").2
        };
        builder.move_to(to_pt(curve[0]));
        builder.cubic_bezier_to(to_pt(curve[3]), to_pt(curve[1]), to_pt(curve[2]));
    }

    for (color, _, builder) in buckets {
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CardFlags {
    lod: Lod,
    selected: bool,
    hovered: bool,
    folded_count: usize,
}

#[allow(clippy::too_many_arguments)]
fn render_standalone_card(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    agent_id: &str,
    state: AgentState,
    rect: Rect,
    flags: CardFlags,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let Some(agent) = session.agent(agent_id) else {
        return div().into_any_element();
    };
    render_card_body(
        session, ctx, layout, agent_id, agent, state, rect, flags, false, false, cx,
    )
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_unified_hover_card(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    agent_id: &str,
    state: AgentState,
    screen_rect: Rect,
    geom: TrayGeometry,
    progress: f32,
    flags: CardFlags,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let Some(agent) = session.agent(agent_id) else {
        return div().into_any_element();
    };
    let reveal_h = (TRAY_H * progress).clamp(0.0, TRAY_H);
    let wrapper_rect = if geom.flipped_above {
        let top = (screen_rect.y - reveal_h).max(0.0);
        Rect::new(
            screen_rect.x,
            top,
            screen_rect.w,
            screen_rect.bottom() - top,
        )
    } else {
        Rect::new(
            screen_rect.x,
            screen_rect.y,
            screen_rect.w,
            screen_rect.h + reveal_h,
        )
    };
    let inner_r = if flags.selected { 6.0 } else { 7.0 };

    let card_body = render_card_body(
        session,
        ctx,
        layout,
        agent_id,
        agent,
        state,
        screen_rect,
        flags,
        true,
        geom.flipped_above,
        cx,
    );
    let watcher_paused = session.is_watcher_agent_paused(agent_id);
    let tray = render_attached_tray(
        ctx,
        layout,
        agent_id,
        agent,
        watcher_paused,
        geom,
        reveal_h,
        progress,
        inner_r,
        cx,
    );

    let mut wrapper = placed(wrapper_rect)
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .overflow_hidden()
        .bg(theme::RAISED)
        .shadow_md();
    wrapper = if flags.selected {
        wrapper.border_2().border_color(theme::FOCUS)
    } else {
        wrapper.border_1().border_color(theme::FOCUS)
    };
    if geom.flipped_above {
        wrapper = wrapper.child(tray).child(card_body);
    } else {
        wrapper = wrapper.child(card_body).child(tray);
    }
    wrapper.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_card_body(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    agent_id: &str,
    agent: &v1::Agent,
    state: AgentState,
    rect: Rect,
    flags: CardFlags,
    inside_unified_wrapper: bool,
    flipped_above: bool,
    cx: &mut Context<DesktopSession>,
) -> gpui::Stateful<gpui::Div> {
    let CardFlags {
        lod,
        selected,
        hovered,
        folded_count,
    } = flags;
    let bump = layout.type_bump;
    let display = agent_display(agent_id, agent, state, session);
    let reconnecting = theme::reconnecting_overlay(state, agent.overlay.as_ref());
    let attempt = agent.overlay.as_ref().map(|o| o.attempt);
    let id_click = agent_id.to_owned();
    let id_hover = agent_id.to_owned();
    let card_bg = if hovered { theme::RAISED } else { theme::PANEL };
    let click_target = ctx.target.clone();
    let click_mission = ctx.mission_id.clone();
    let hover_target = ctx.target.clone();

    let inner_r = if selected { 6.0 } else { 7.0 };
    let mut card = if inside_unified_wrapper {
        let base = div()
            .id(SharedString::from(format!("tree-card-{agent_id}")))
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_hidden();
        if flipped_above {
            base.rounded_t(px(0.0)).rounded_b(px(inner_r))
        } else {
            base.rounded_t(px(inner_r)).rounded_b(px(0.0))
        }
    } else {
        let base = placed(rect)
            .id(SharedString::from(format!("tree-card-{agent_id}")))
            .rounded(px(8.0));
        if selected {
            base.border_2().border_color(theme::FOCUS)
        } else if hovered {
            base.border_1().border_color(theme::FOCUS)
        } else {
            base.border_1().border_color(theme::CARD_EDGE)
        }
    };

    card = card
        .flex()
        .flex_col()
        .justify_between()
        .bg(card_bg)
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, _: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                open_tree_agent_inline(
                    s,
                    &click_target,
                    &click_mission,
                    &id_click,
                    window.window_handle().window_id(),
                    cx,
                );
            }),
        )
        .on_hover(cx.listener(move |s, is_hovered: &bool, window, cx| {
            handle_surface_hover(s, &hover_target, &id_hover, true, *is_hovered, window, cx);
        }));

    let id_right = agent_id.to_owned();
    let right_mission = ctx.mission_id.clone();
    card = card.on_mouse_down(
        MouseButton::Right,
        cx.listener(move |s, event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            open_tree_context_menu(
                s,
                &right_mission,
                &id_right,
                MenuAnchor::new(f32::from(event.position.x), f32::from(event.position.y)),
                Some(window.window_handle().window_id()),
                cx,
            );
        }),
    );

    let top_bar_r = if inside_unified_wrapper && flipped_above {
        0.0
    } else {
        inner_r
    };
    let top_bar = div()
        .w_full()
        .h(px(2.0))
        .flex_none()
        .rounded_t(px(top_bar_r))
        .bg(state.color());

    match lod {
        Lod::Micro => {
            let mut body = div()
                .flex_1()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(6.0))
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(components::icon(
                            theme::role_icon_name(&agent.role_key),
                            12.0,
                            theme::MUTED,
                        ))
                        .child(components::icon(state.icon_name(), 12.0, state.color())),
                );
            if matches!(state, AgentState::NeedsYou | AgentState::Failed) {
                body = body.child(div().size(px(6.0)).rounded_full().bg(state.color()));
            }
            if folded_count > 0 {
                body = body.child(components::mono(
                    theme::size::MONO_COUNTER,
                    theme::MUTED,
                    format!("+{folded_count}"),
                ));
            }
            card.child(top_bar).child(body)
        }
        Lod::Compact => {
            let mut body = div()
                .flex_1()
                .flex()
                .flex_col()
                .justify_between()
                .p(px(8.0))
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .min_w_0()
                                .overflow_hidden()
                                .child(components::icon(
                                    theme::role_icon_name(&agent.role_key),
                                    13.0,
                                    theme::MUTED,
                                ))
                                .child(
                                    components::text(
                                        theme::size::CHROME + bump,
                                        theme::INK,
                                        display.title,
                                    )
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate(),
                                ),
                        )
                        .child(components::icon(state.icon_name(), 13.0, state.color())),
                );
            if matches!(state, AgentState::NeedsYou | AgentState::Failed) {
                body = body.child(
                    components::text(theme::size::TRAY_LABEL, state.color(), state.label())
                        .truncate(),
                );
            } else if reconnecting.is_some() {
                body = body.child(components::reconnecting_badge(attempt));
            } else if folded_count > 0 {
                body = body.child(render_folded_chip(
                    &ctx.target,
                    agent_id,
                    folded_count,
                    false,
                    cx,
                ));
            }
            card.child(top_bar).child(body)
        }
        Lod::Full => {
            let dense_card = rect.w < 200.0;
            let progress_track = div()
                .w_full()
                .h(px(3.0))
                .rounded(px(2.0))
                .bg(theme::TRACK)
                .child(
                    div()
                        .h_full()
                        .w(relative(display.progress.clamp(0.0, 1.0)))
                        .rounded(px(2.0))
                        .bg(state.color()),
                );

            if dense_card {
                let header = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .min_w_0()
                    .overflow_hidden()
                    .child(role_badge(&agent.role_key, 18.0, 11.0))
                    .child(
                        components::text(12.0 + bump, theme::INK, display.title)
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate(),
                    );

                let mut status_row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(px(3.0))
                            .whitespace_nowrap()
                            .child(components::icon(
                                state.icon_name(),
                                11.0 + bump,
                                state.color(),
                            ))
                            .child(
                                components::text(10.5 + bump, state.color(), state.label())
                                    .font_weight(FontWeight::MEDIUM),
                            ),
                    );
                if folded_count > 0 {
                    status_row = status_row.child(render_folded_chip(
                        &ctx.target,
                        agent_id,
                        folded_count,
                        true,
                        cx,
                    ));
                } else {
                    status_row = status_row.child(
                        components::mono(10.0 + bump, theme::TERTIARY, display.metric)
                            .min_w_0()
                            .truncate(),
                    );
                }

                let detail_row = if reconnecting.is_some() {
                    components::reconnecting_badge(attempt).into_any_element()
                } else {
                    components::text(11.0 + bump, theme::MUTED, display.summary)
                        .truncate()
                        .into_any_element()
                };

                let body = div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .px(px(7.0))
                    .py(px(6.0))
                    .gap(px(3.0))
                    .child(header)
                    .child(status_row)
                    .child(detail_row)
                    .child(progress_track);

                return card.child(top_bar).child(body);
            }

            let compact_h = rect.h < 105.0;
            // Portrait fits four columns at ~0.8 zoom, so the state label moves off the title row.
            let narrow = rect.w < 240.0;
            let px_pad = if compact_h { 8.0 } else { 10.0 };
            let py_pad = if compact_h { 6.0 } else { 8.0 };
            let title_size = if compact_h {
                12.5
            } else {
                theme::size::NODE_TITLE
            };
            let chip_bg = if hovered { theme::TILE } else { theme::RAISED };

            let header = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .min_w_0()
                        .overflow_hidden()
                        .child(if compact_h {
                            role_badge(&agent.role_key, 20.0, 12.0)
                        } else {
                            components::role_tile(&agent.role_key).flex_none()
                        })
                        .child(
                            components::text(title_size + bump, theme::INK, display.title)
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .truncate(),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .whitespace_nowrap()
                        .child(components::icon(
                            state.icon_name(),
                            12.0 + bump,
                            state.color(),
                        ))
                        .when(!narrow, |row| {
                            row.child(
                                components::text(
                                    theme::size::TRAY_LABEL + bump,
                                    state.color(),
                                    state.label(),
                                )
                                .font_weight(FontWeight::MEDIUM),
                            )
                        }),
                );

            let summary_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .min_w_0()
                .overflow_hidden()
                .when(narrow, |row| {
                    row.child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            state.color(),
                            format!("{} ·", state.label()),
                        )
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM),
                    )
                })
                .child(
                    components::text(
                        theme::size::CHROME_SMALL + bump,
                        theme::MUTED,
                        display.summary,
                    )
                    .min_w_0()
                    .truncate(),
                );
            let mut middle = div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .overflow_hidden()
                .child(summary_row);
            if reconnecting.is_some() {
                middle = middle.child(components::reconnecting_badge(attempt));
            }

            let meta_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .min_w_0()
                .overflow_hidden()
                .child(if folded_count > 0 {
                    render_folded_chip(&ctx.target, agent_id, folded_count, false, cx)
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(18.0))
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .bg(chip_bg)
                        .whitespace_nowrap()
                        .child(components::mono(
                            theme::size::MONO_COUNTER + bump,
                            theme::MUTED,
                            display.stage_chip,
                        ))
                        .into_any_element()
                })
                .child(
                    components::mono(
                        theme::size::MONO_COUNTER + bump,
                        theme::TERTIARY,
                        display.metric,
                    )
                    .flex_none()
                    .whitespace_nowrap(),
                );

            let body = div()
                .flex_1()
                .flex()
                .flex_col()
                .justify_between()
                .px(px(px_pad))
                .py(px(py_pad))
                .gap(px(4.0))
                .child(header)
                .child(middle)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(meta_row)
                        .child(progress_track),
                );

            card.child(top_bar).child(body)
        }
    }
}

fn render_folded_chip(
    target: &TreeInteractionTarget,
    agent_id: &str,
    folded_count: usize,
    compact: bool,
    cx: &mut Context<DesktopSession>,
) -> gpui::Stateful<gpui::Div> {
    let label = if compact {
        format!("+{folded_count}")
    } else {
        format!("+{folded_count} folded")
    };
    div()
        .id(SharedString::from(format!("tree-fold-{agent_id}")))
        .flex()
        .flex_none()
        .items_center()
        .h(px(if compact { 16.0 } else { 18.0 }))
        .px(px(if compact { 4.5 } else { 6.0 }))
        .rounded(px(4.0))
        .bg(theme::RAISED)
        .border_1()
        .border_color(theme::LINE)
        .cursor_pointer()
        .whitespace_nowrap()
        .hover(|s| s.border_color(theme::HOVER_EDGE))
        .child(components::mono(
            if compact {
                9.5
            } else {
                theme::size::MONO_COUNTER
            },
            theme::BODY,
            label,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener({
                let target = target.clone();
                move |s, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    clear_window_hover_for_interaction(window.window_handle().window_id(), cx);
                    target.update(s, cx, |v| {
                        v.hovered_agent_id = None;
                        v.expanded_folded = !v.expanded_folded;
                        v.reset_camera();
                    });
                }
            }),
        )
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
}

#[allow(clippy::too_many_arguments)]
fn render_attached_tray(
    ctx: &TreeCtx,
    layout: &LayoutRects,
    agent_id: &str,
    agent: &v1::Agent,
    watcher_paused: bool,
    geom: TrayGeometry,
    reveal_h: f32,
    progress: f32,
    inner_r: f32,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let actions =
        tray_actions_for_stop_kind_and_watcher(operational_stop_kind(Some(agent)), watcher_paused);
    let hover_id = agent_id.to_owned();
    let hover_target = ctx.target.clone();
    let menu_anchor = more_button_menu_anchor(layout, geom);

    let right_id = agent_id.to_owned();
    let right_mission = ctx.mission_id.clone();
    let mut tray = div()
        .id(SharedString::from(format!("tree-tray-{agent_id}")))
        .flex()
        .flex_col()
        .flex_none()
        .w_full()
        .h(px(reveal_h))
        .overflow_hidden()
        .opacity(progress)
        .bg(theme::TRAY)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                open_tree_context_menu(
                    s,
                    &right_mission,
                    &right_id,
                    MenuAnchor::new(f32::from(event.position.x), f32::from(event.position.y)),
                    Some(window.window_handle().window_id()),
                    cx,
                );
            }),
        )
        .on_hover(cx.listener(move |s, is_hovered: &bool, window, cx| {
            handle_surface_hover(s, &hover_target, &hover_id, false, *is_hovered, window, cx);
        }));

    tray = if geom.flipped_above {
        tray.justify_end().rounded_t(px(inner_r)).rounded_b(px(0.0))
    } else {
        tray.justify_start()
            .rounded_t(px(0.0))
            .rounded_b(px(inner_r))
    };

    let divider = div()
        .w_full()
        .h(px(1.0))
        .flex_none()
        .bg(theme::hairline_rgba());

    let pad_x = if geom.compact { 4.0 } else { 6.0 };
    let gap_x = if geom.compact { 2.0 } else { 4.0 };
    let label_size = if geom.compact {
        11.0 + bump
    } else {
        theme::size::TRAY_LABEL + bump
    };

    let mut left_group = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .gap(px(gap_x));
    let mut right_group = div().flex().flex_row().flex_none().items_center();

    for (idx, action) in actions.into_iter().enumerate() {
        let target_id = agent_id.to_owned();
        let target = ctx.target.clone();
        let mission_id = ctx.mission_id.clone();
        let kind = action.kind;
        let is_more = kind == TrayActionKind::More;

        let mut btn = div()
            .id(SharedString::from(format!("tray-{agent_id}-{idx}")))
            .flex()
            .items_center()
            .justify_center()
            .h(px(20.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .font_family(theme::FONT_SANS)
            .text_size(px(label_size))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::BODY)
            .hover(move |s| {
                if action.danger {
                    s.bg(theme::STATUS_RED).text_color(theme::DANGER)
                } else {
                    s.bg(theme::RAISED).text_color(theme::INK)
                }
            });

        if is_more {
            btn = btn.flex_none().w(px(MORE_BUTTON_W)).child(components::icon(
                "ellipsis",
                13.0,
                theme::BODY,
            ));
        } else {
            btn = btn
                .flex_row()
                .gap(px(if geom.compact { 3.0 } else { 4.0 }))
                .min_w_0()
                .px(px(if geom.compact { 4.0 } else { 6.0 }))
                .whitespace_nowrap();
            if let Some(icon_name) = action.icon {
                btn = btn.child(components::icon(icon_name, 11.0, theme::BODY));
            }
            btn = btn.child(div().min_w_0().truncate().child(action.label));
        }

        btn = btn.on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            match kind {
                TrayActionKind::Open => {
                    open_tree_agent_inline(
                        s,
                        &target,
                        &mission_id,
                        &target_id,
                        window.window_handle().window_id(),
                        cx,
                    );
                }
                TrayActionKind::Stop
                | TrayActionKind::StopSubtree
                | TrayActionKind::Pause
                | TrayActionKind::Resume
                | TrayActionKind::Kill => {
                    if let Some(agent_target) =
                        resolve_tree_agent_target(s, &mission_id, &target_id)
                    {
                        s.dispatch_agent_action(
                            agent_target,
                            AgentAction::StopAgentOrSubtree,
                            window,
                            cx,
                        );
                    } else {
                        s.stop_agent(&target_id, cx);
                    }
                }
                TrayActionKind::More => {
                    open_tree_context_menu(
                        s,
                        &mission_id,
                        &target_id,
                        menu_anchor,
                        Some(window.window_handle().window_id()),
                        cx,
                    );
                }
                TrayActionKind::Split
                | TrayActionKind::Todos
                | TrayActionKind::Focus
                | TrayActionKind::Logs => {}
            }
        }));

        if action.separator_before {
            right_group = right_group.child(btn);
        } else {
            left_group = left_group.child(btn);
        }
    }

    let action_row = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(TRAY_H - 1.0))
        .px(px(pad_x))
        .gap(px(gap_x))
        .child(left_group)
        .child(right_group);

    if geom.flipped_above {
        tray.child(action_row).child(divider).into_any_element()
    } else {
        tray.child(divider).child(action_row).into_any_element()
    }
}

fn clamp_minimap_viewport(vp_rect: Rect, inner: Rect) -> Rect {
    let x0 = vp_rect.x.clamp(inner.x, (inner.right() - 6.0).max(inner.x));
    let y0 = vp_rect
        .y
        .clamp(inner.y, (inner.bottom() - 6.0).max(inner.y));
    let x1 = vp_rect
        .right()
        .clamp((x0 + 6.0).min(inner.right()), inner.right());
    let y1 = vp_rect
        .bottom()
        .clamp((y0 + 6.0).min(inner.bottom()), inner.bottom());
    Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
}

fn render_minimap(
    ctx: &TreeCtx,
    layout: &LayoutRects,
    body_rect: Rect,
    mm_rect: Rect,
    minimap: Arc<MinimapCache>,
    camera: Camera,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let inner = Rect::new(
        MINIMAP_PAD,
        MINIMAP_PAD,
        (mm_rect.w - MINIMAP_PAD * 2.0).max(1.0),
        (mm_rect.h - MINIMAP_PAD * 2.0).max(1.0),
    );
    let world = minimap.world;
    let vp_rect = minimap.viewport_rect(&camera, body_rect.w, body_rect.h, inner);
    debug_assert!(minimap.buckets.len() <= MINIMAP_BUCKETS_MAX);

    let paint_map = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let cols = minimap.cols;
            let rows = minimap.rows;
            if cols > 0 && rows > 0 && !minimap.buckets.is_empty() {
                let cw = inner.w / cols as f32;
                let ch = inner.h / rows as f32;
                let pill_w = (cw - 2.0).clamp(3.0, 18.0);
                let pill_h = (ch - 2.0).clamp(3.0, 8.0);
                let cell_center = |idx: usize| -> (f32, f32) {
                    let col = idx % cols;
                    let row = idx / cols;
                    (
                        inner.x + (col as f32 + 0.5) * cw,
                        inner.y + (row as f32 + 0.5) * ch,
                    )
                };

                if !minimap.links.is_empty() {
                    let mut links_path = PathBuilder::stroke(px(1.0));
                    for &(pb, cb) in &minimap.links {
                        let (ax, ay) = cell_center(usize::from(pb));
                        let (bx, by) = cell_center(usize::from(cb));
                        let mid_x = (ax + bx) * 0.5;
                        links_path
                            .move_to(point(bounds.origin.x + px(ax), bounds.origin.y + px(ay)));
                        links_path
                            .line_to(point(bounds.origin.x + px(mid_x), bounds.origin.y + px(ay)));
                        links_path
                            .line_to(point(bounds.origin.x + px(mid_x), bounds.origin.y + px(by)));
                        links_path
                            .line_to(point(bounds.origin.x + px(bx), bounds.origin.y + px(by)));
                    }
                    if let Ok(path) = links_path.build() {
                        window.paint_path(path, theme::EDGE.alpha(0.55));
                    }
                }

                for (i, bucket) in minimap.buckets.iter().enumerate() {
                    let Some(dom) = bucket.dominant() else {
                        continue;
                    };
                    let (cx, cy) = cell_center(i);
                    let alpha = (0.45 + (bucket.total().min(8) as f32) * 0.065).min(0.95);
                    let cell = Bounds::new(
                        point(
                            bounds.origin.x + px(cx - pill_w * 0.5),
                            bounds.origin.y + px(cy - pill_h * 0.5),
                        ),
                        size(px(pill_w), px(pill_h)),
                    );
                    window.paint_quad(fill(cell, dom.color().alpha(alpha)));
                }
            }
            // Camera update paints strictly this single stroked viewport rectangle (four lines).
            let clamped = clamp_minimap_viewport(vp_rect, inner);
            let _ = rect_outline(clamped);
            window.paint_quad(outline(
                Bounds::new(
                    point(
                        bounds.origin.x + px(clamped.x),
                        bounds.origin.y + px(clamped.y),
                    ),
                    size(px(clamped.w), px(clamped.h)),
                ),
                theme::PATH,
                BorderStyle::Solid,
            ));
        },
    )
    .size_full();

    let mm_origin = (
        layout.panel_body.x + mm_rect.x + MINIMAP_PAD,
        layout.panel_body.y + mm_rect.y + MINIMAP_PAD,
    );
    let layout_mm = *layout;
    let mm_target = ctx.target.clone();
    let pan_to_point = move |s: &mut DesktopSession,
                             pos: Point<Pixels>,
                             window_id: WindowId,
                             cx: &mut Context<DesktopSession>| {
        if world.w <= 0.0 || world.h <= 0.0 {
            return;
        }
        let fx = ((f32::from(pos.x) - mm_origin.0) / inner.w).clamp(0.0, 1.0);
        let fy = ((f32::from(pos.y) - mm_origin.1) / inner.h).clamp(0.0, 1.0);
        let wx = world.x + fx * world.w;
        let wy = world.y + fy * world.h;
        move_camera(&mm_target, s, &layout_mm, world, window_id, cx, |cam| {
            cam.pan = (
                wx - body_rect.w / (2.0 * cam.zoom),
                wy - body_rect.h / (2.0 * cam.zoom),
            );
        });
    };
    let pan_move = pan_to_point.clone();

    placed(mm_rect)
        .id("tree-minimap")
        .rounded(px(8.0))
        .bg(theme::NAV)
        .border_1()
        .border_color(theme::LINE)
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let win_id = window.window_handle().window_id();
                cx.default_global::<hover::TreeWindowRegistry>()
                    .slot_mut(win_id)
                    .drag = hover::DragState::Minimap;
                pan_to_point(s, event.position, win_id, cx);
            }),
        )
        .on_mouse_move(cx.listener(move |s, event: &MouseMoveEvent, window, cx| {
            let win_id = window.window_handle().window_id();
            let dragging_minimap = matches!(
                cx.default_global::<hover::TreeWindowRegistry>()
                    .slot_mut(win_id)
                    .drag,
                hover::DragState::Minimap
            );
            if event.dragging() && dragging_minimap {
                pan_move(s, event.position, win_id, cx);
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|_, _: &MouseUpEvent, window, cx| {
                cx.stop_propagation();
                let win_id = window.window_handle().window_id();
                cx.default_global::<hover::TreeWindowRegistry>()
                    .slot_mut(win_id)
                    .drag = hover::DragState::None;
            }),
        )
        .child(paint_map)
        .into_any_element()
}

fn render_zoom_controls(
    ctx: &TreeCtx,
    layout: &LayoutRects,
    body_rect: Rect,
    world: Rect,
    camera: Camera,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let center = (body_rect.w / 2.0, body_rect.h / 2.0);
    let layout_out = *layout;
    let layout_in = *layout;
    let out_target = ctx.target.clone();
    let in_target = ctx.target.clone();
    let pct = format!("{}%", (camera.zoom * 100.0).round() as i32);

    div()
        .absolute()
        .left(px(MINIMAP_MARGIN))
        .bottom(px(MINIMAP_MARGIN))
        .flex()
        .flex_row()
        .items_center()
        .h(px(28.0))
        .rounded(px(8.0))
        .bg(theme::NAV)
        .border_1()
        .border_color(theme::LINE)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()),
        )
        .child(
            div()
                .id("tree-zoom-out")
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.0))
                .cursor_pointer()
                .text_color(theme::BODY)
                .hover(|s| s.text_color(theme::INK))
                .child(components::icon("minus", 12.0, theme::BODY))
                .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                    move_camera(
                        &out_target,
                        s,
                        &layout_out,
                        world,
                        window.window_handle().window_id(),
                        cx,
                        |cam| {
                            cam.zoom_at(center, cam.zoom / ZOOM_STEP);
                        },
                    );
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .min_w(px(44.0))
                .px(px(4.0))
                .border_x_1()
                .border_color(theme::HAIRLINE)
                .child(components::mono(
                    theme::size::MONO_COUNTER + bump,
                    theme::MUTED,
                    pct,
                )),
        )
        .child(
            div()
                .id("tree-zoom-in")
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.0))
                .cursor_pointer()
                .text_color(theme::BODY)
                .hover(|s| s.text_color(theme::INK))
                .child(components::icon("plus", 12.0, theme::BODY))
                .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                    move_camera(
                        &in_target,
                        s,
                        &layout_in,
                        world,
                        window.window_handle().window_id(),
                        cx,
                        |cam| {
                            cam.zoom_at(center, cam.zoom * ZOOM_STEP);
                        },
                    );
                })),
        )
        .into_any_element()
}

fn render_outline(
    session: &DesktopSession,
    ctx: &TreeCtx,
    layout: &LayoutRects,
    tree_layout: &TreeLayout,
    folded_counts: &HashMap<String, usize>,
    cx: &mut Context<DesktopSession>,
) -> AnyElement {
    let bump = layout.type_bump;
    let order = preorder_indices(tree_layout);
    let mut list = div()
        .id("tree-outline-list")
        .flex()
        .flex_col()
        .size_full()
        .overflow_y_scroll()
        .bg(theme::BG)
        .p(px(10.0))
        .gap(px(2.0));

    for idx in order {
        let card = &tree_layout.cards[idx];
        let Some(agent) = session.agent(&card.id) else {
            continue;
        };
        let display = agent_display(&card.id, agent, card.state, session);
        let selected = ctx.view.selected_agent_id.as_deref() == Some(card.id.as_str());
        let reconnecting = theme::reconnecting_overlay(card.state, agent.overlay.as_ref());
        let attempt = agent.overlay.as_ref().map(|o| o.attempt);
        let folded = folded_counts.get(&card.id).copied().unwrap_or(0);
        let row_id = card.id.clone();
        let open_id = card.id.clone();
        let row_target = ctx.target.clone();
        let open_target = ctx.target.clone();
        let row_mission = ctx.mission_id.clone();
        let open_mission = ctx.mission_id.clone();

        let mut row = div()
            .id(SharedString::from(format!("outline-row-{}", card.id)))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(34.0))
            .pl(px(10.0 + card.depth as f32 * 20.0))
            .pr(px(10.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if selected { theme::RAISED } else { theme::BG })
            .border_1()
            .border_color(if selected { theme::FOCUS } else { theme::BG })
            .hover(|s| s.bg(theme::PANEL))
            .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                open_tree_agent_inline(
                    s,
                    &row_target,
                    &row_mission,
                    &row_id,
                    window.window_handle().window_id(),
                    cx,
                );
            }));

        let right_id = card.id.clone();
        let right_mission = ctx.mission_id.clone();
        row = row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                open_tree_context_menu(
                    s,
                    &right_mission,
                    &right_id,
                    MenuAnchor::new(f32::from(event.position.x), f32::from(event.position.y)),
                    Some(window.window_handle().window_id()),
                    cx,
                );
            }),
        );

        let mut left = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .overflow_hidden()
            .child(role_badge(&agent.role_key, 20.0, 12.0))
            .child(
                components::text(
                    theme::size::CHROME + bump,
                    if selected { theme::INK } else { theme::BODY },
                    display.title,
                )
                .font_weight(FontWeight::MEDIUM)
                .truncate(),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .whitespace_nowrap()
                    .child(components::icon(
                        card.state.icon_name(),
                        12.0 + bump,
                        card.state.color(),
                    ))
                    .child(
                        components::text(
                            theme::size::CHROME_SMALL + bump,
                            card.state.color(),
                            card.state.label(),
                        )
                        .font_weight(FontWeight::MEDIUM),
                    ),
            );
        if reconnecting.is_some() {
            left = left.child(components::reconnecting_badge(attempt));
        }
        if folded > 0 {
            left = left.child(render_folded_chip(&ctx.target, &card.id, folded, false, cx));
        }

        let right = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(components::mono(
                theme::size::MONO_COUNTER + bump,
                theme::TERTIARY,
                display.metric,
            ))
            .child(
                div()
                    .id(SharedString::from(format!("outline-open-{}", card.id)))
                    .flex()
                    .items_center()
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .bg(theme::PANEL)
                    .border_1()
                    .border_color(theme::CARD_EDGE)
                    .text_size(theme::type_px(theme::size::TRAY_LABEL, bump))
                    .text_color(theme::BODY)
                    .hover(|s| s.border_color(theme::HOVER_EDGE).text_color(theme::INK))
                    .child("Open")
                    .on_click(cx.listener(move |s, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        open_tree_agent_inline(
                            s,
                            &open_target,
                            &open_mission,
                            &open_id,
                            window.window_handle().window_id(),
                            cx,
                        );
                    })),
            );

        row = row.child(left).child(right);
        list = list.child(row);
    }

    list.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::compute_layout_with_split;
    use crate::session::PanelTab;

    #[test]
    fn hover_tray_has_exactly_three_everyday_actions_per_role() {
        let worker = tray_actions("worker", AgentState::Running, false);
        assert_eq!(
            worker.iter().map(|a| a.kind).collect::<Vec<_>>(),
            vec![
                TrayActionKind::Open,
                TrayActionKind::Stop,
                TrayActionKind::More,
            ]
        );
        assert_eq!(worker[0].label, "Open");
        assert_eq!(worker[1].label, "Stop");
        assert!(worker[1].danger);
        assert!(worker[2].separator_before);

        let lead = tray_actions("lead", AgentState::Running, true);
        assert_eq!(
            lead.iter().map(|a| a.kind).collect::<Vec<_>>(),
            vec![
                TrayActionKind::Open,
                TrayActionKind::StopSubtree,
                TrayActionKind::More,
            ]
        );
        assert_eq!(lead[1].label, "Stop subtree");
        assert!(lead[1].danger);

        let watcher = tray_actions("watcher", AgentState::Waiting, false);
        assert_eq!(
            watcher.iter().map(|a| a.kind).collect::<Vec<_>>(),
            vec![
                TrayActionKind::Open,
                TrayActionKind::Pause,
                TrayActionKind::More,
            ]
        );
        assert_eq!(watcher[1].label, "Pause");
        assert_eq!(watcher[1].icon, Some("pause"));
        assert!(!watcher[1].danger);

        let paused_watcher = tray_actions("watcher", AgentState::Stopped, false);
        assert_eq!(
            paused_watcher.iter().map(|a| a.kind).collect::<Vec<_>>(),
            vec![
                TrayActionKind::Open,
                TrayActionKind::Resume,
                TrayActionKind::More,
            ]
        );
        assert_eq!(paused_watcher[1].label, "Resume");
        assert_eq!(paused_watcher[1].icon, Some("play"));
        assert!(!paused_watcher[1].danger);

        let queued_watcher = v1::Agent {
            role_key: "watcher".to_owned(),
            state: Some(v1::AgentState::Queued as i32),
            ..Default::default()
        };
        let queued_actions = tray_actions_for_agent(&queued_watcher);
        assert_eq!(queued_actions[1].kind, TrayActionKind::Resume);
        assert_eq!(queued_actions[1].label, "Resume");
        assert_eq!(queued_actions[1].icon, Some("play"));
        assert!(!queued_actions[1].danger);

        let active_watcher = v1::Agent {
            role_key: "watcher".to_owned(),
            state: Some(v1::AgentState::Waiting as i32),
            ..Default::default()
        };
        let active_actions = tray_actions_for_agent(&active_watcher);
        assert_eq!(active_actions[1].kind, TrayActionKind::Pause);
        assert_eq!(active_actions[1].label, "Pause");
        assert_eq!(active_actions[1].icon, Some("pause"));

        let parent_worker = v1::Agent {
            role_key: "worker".to_owned(),
            child_count: 2,
            ..Default::default()
        };
        let parent_actions =
            tray_actions_for_stop_kind(operational_stop_kind(Some(&parent_worker)));
        assert_eq!(parent_actions[1].kind, TrayActionKind::StopSubtree);
    }

    #[test]
    fn tray_height_is_30px_and_more_anchor_aligns_below_ellipsis() {
        assert_eq!(TRAY_H, 30.0);
        let layout = compute_layout_with_split(
            1440.0,
            900.0,
            DensityMode::Dense,
            false,
            PanelTab::Tree,
            false,
            crate::layout::PORTRAIT_TOP_FRACTION,
        );
        let card = Rect::new(367.0, 345.0, 156.0, 100.0);
        let geom = tray_geometry(card, layout.panel_body.h, 1.0).expect("tray fits below");
        assert!(!geom.flipped_above);
        assert_eq!(geom.rect, Rect::new(367.0, 445.0, 156.0, 30.0));
        let anchor = more_button_menu_anchor(&layout, geom);
        assert_eq!(
            anchor,
            MenuAnchor::new(
                (layout.panel_body.x + 523.0 - 1.0 - 4.0 - MORE_BUTTON_W).round(),
                (layout.panel_body.y + 475.0 + 4.0).round(),
            )
        );

        let low_card = Rect::new(367.0, layout.panel_body.h - 110.0, 156.0, 100.0);
        let flipped = tray_geometry(low_card, layout.panel_body.h, 1.0).expect("tray flips above");
        assert!(flipped.flipped_above);
        let flipped_anchor = more_button_menu_anchor(&layout, flipped);
        assert_eq!(
            flipped_anchor.y,
            (layout.panel_body.y + flipped.rect.y - 4.0).round()
        );
    }

    #[test]
    fn portrait_autofit_tracks_resized_panel_while_custom_camera_persists() {
        let world = Rect::new(0.0, 0.0, 1288.0, 452.0);
        let tall = compute_layout_with_split(
            1080.0,
            1920.0,
            DensityMode::Dense,
            false,
            PanelTab::Tree,
            false,
            0.55,
        );
        let short = compute_layout_with_split(
            1080.0,
            1920.0,
            DensityMode::Dense,
            false,
            PanelTab::Tree,
            false,
            0.30,
        );
        let mut view = TreeViewState::default();
        let cam_tall = effective_camera(&view, &tall, DensityMode::Dense, world);
        let cam_short = effective_camera(&view, &short, DensityMode::Dense, world);
        assert_ne!(cam_tall, cam_short);

        let mut custom = cam_tall;
        custom.zoom_at((300.0, 200.0), custom.zoom * 1.25);
        write_camera(&mut view, &tall, DensityMode::Dense, custom);
        assert!(view.camera_custom);
        let after_return = effective_camera(&view, &tall, DensityMode::Dense, world);
        assert!((after_return.zoom - custom.zoom).abs() < 1e-4);
        assert!((after_return.pan.0 - custom.pan.0).abs() < 1e-3);
        assert!((after_return.pan.1 - custom.pan.1).abs() < 1e-3);
    }

    #[gpui::test]
    fn other_window_context_menu_never_freezes_hover_or_blocks_tree_keys(
        cx: &mut gpui::TestAppContext,
    ) {
        use akort_client::shadow::atlas::ENV_LOCAL;
        use akort_client::{AkortStore, BackendMode, DeviceScope, connect};
        use gpui::{AppContext as _, VisualContext as _, size};

        use crate::RootView;
        use crate::session::{WindowKey, bootstrap_store};
        use crate::views::popout::PopoutView;
        use crate::views::shortcuts::register_keybindings;

        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
        let (store, shadow, mission_id) = rt.block_on(async {
            let connected = connect(BackendMode::Shadow).await.expect("shadow connects");
            let scope = DeviceScope {
                environment_id: ENV_LOCAL.to_owned(),
                principal_id: "owner-test".to_owned(),
                device_id: "device-tree-window-scope-test".to_owned(),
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
                mission_id.clone(),
                DensityMode::Dense,
                cx,
            )
        });

        let (_root, main_vcx) =
            cx.add_window_view(|window, cx| RootView::new(session.clone(), window, cx));
        let mut main_vcx = main_vcx.clone();
        main_vcx.simulate_resize(size(px(1440.0), px(900.0)));
        main_vcx.run_until_parked();
        let main_win_id = main_vcx.window_handle().window_id();

        let (_popout, popout_vcx) = cx.add_window_view(|window, cx| {
            PopoutView::new(session.clone(), WindowKey::tree(mission_id), window, cx)
        });
        let mut popout_vcx = popout_vcx.clone();
        popout_vcx.simulate_resize(size(px(1100.0), px(820.0)));
        popout_vcx.run_until_parked();
        let popout_win_id = popout_vcx.window_handle().window_id();

        // Context menu opened in pop-out must not freeze hover keepalive in the main window.
        session.update(&mut popout_vcx, |s, cx| {
            s.open_context_menu_in_window(
                AGENT_MAP_VIEW.to_owned(),
                (260.0, 220.0),
                Some(popout_win_id),
                cx,
            );
        });
        main_vcx.update(|window, cx| {
            session.update(cx, |s, cx| {
                handle_surface_hover(
                    s,
                    &TreeInteractionTarget::MainWindow,
                    AGENT_MAP_VIEW,
                    true,
                    true,
                    window,
                    cx,
                );
                handle_surface_hover(
                    s,
                    &TreeInteractionTarget::MainWindow,
                    AGENT_MAP_VIEW,
                    true,
                    false,
                    window,
                    cx,
                );
            });
        });
        main_vcx.update(|_, cx| {
            let slot = cx
                .default_global::<hover::TreeWindowRegistry>()
                .slot(main_win_id)
                .expect("main window hover slot");
            assert!(
                slot.hover.pending_close_gen.is_some(),
                "pop-out context menu must not suppress main window hover close grace"
            );
        });

        // Main-window tree selection change must not clobber the pop-out's open context menu.
        main_vcx.update(|_, cx| {
            session.update(cx, |s, cx| {
                TreeInteractionTarget::MainWindow.update(s, cx, |v| {
                    v.selected_agent_id = Some(AGENT_PR_WATCH.to_owned());
                });
            });
        });
        session.read_with(&main_vcx, |s, _| {
            assert_eq!(s.selected_agent_id.as_deref(), Some(AGENT_PR_WATCH));
            assert_eq!(
                s.context_menu.as_ref().and_then(|m| m.window_id),
                Some(popout_win_id),
                "main window selection update must not close pop-out context menu"
            );
        });
    }
}
