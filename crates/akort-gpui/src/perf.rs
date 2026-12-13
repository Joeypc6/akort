//! Pure 120fps Tree math: left-to-right layout, viewport culling, zoom LOD, edge curves and the bounded minimap cache.

use std::collections::HashMap;

use crate::layout::Rect;
use crate::theme::AgentState;

/// One agent as the Tree layout sees it; metrics and hover never enter layout.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNodeInput {
    pub id: String,
    pub parent_id: Option<String>,
    /// Stable service order among siblings; ties break by ID.
    pub order: u64,
    pub state: AgentState,
}

/// Card and pitch geometry for one board density (world units at zoom 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreeMetrics {
    pub card_w: f32,
    pub card_h: f32,
    pub column_pitch: f32,
    pub sibling_pitch: f32,
}

impl TreeMetrics {
    /// Board 101 Guided: 256×120 cards, 320 column pitch, 160 sibling pitch (40px vertical gap).
    pub const GUIDED: TreeMetrics = TreeMetrics {
        card_w: 256.0,
        card_h: 120.0,
        column_pitch: 320.0,
        sibling_pitch: 160.0,
    };
    /// Board 102 Dense: 156×100 cards, 178 column pitch, 138 sibling pitch (38px vertical gap for L4 tray clearance).
    pub const DENSE: TreeMetrics = TreeMetrics {
        card_w: 156.0,
        card_h: 100.0,
        column_pitch: 178.0,
        sibling_pitch: 138.0,
    };
    /// Board 122 at 4K: 272×120 cards, 352 column pitch, 160 sibling pitch (40px vertical gap).
    pub const WIDE: TreeMetrics = TreeMetrics {
        card_w: 272.0,
        card_h: 120.0,
        column_pitch: 352.0,
        sibling_pitch: 160.0,
    };
    /// Board 201 portrait: 256×120 cards, 344 column pitch, 166 sibling pitch.
    pub const PORTRAIT: TreeMetrics = TreeMetrics {
        card_w: 256.0,
        card_h: 120.0,
        column_pitch: 344.0,
        sibling_pitch: 166.0,
    };
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardPos {
    pub id: String,
    pub depth: usize,
    pub rect: Rect,
    pub state: AgentState,
    pub parent: Option<usize>,
}

impl CardPos {
    pub fn right_mid(&self) -> (f32, f32) {
        (self.rect.right(), self.rect.y + self.rect.h / 2.0)
    }

    pub fn left_mid(&self) -> (f32, f32) {
        (self.rect.x, self.rect.y + self.rect.h / 2.0)
    }
}

/// Edge index by column with a conservative y-interval for culling.
#[derive(Debug, Clone, PartialEq)]
struct EdgeSpan {
    parent: usize,
    child: usize,
    y_min: f32,
    y_max: f32,
}

/// Immutable layout for one topology revision.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeLayout {
    pub cards: Vec<CardPos>,
    pub world: Rect,
    pub metrics: TreeMetrics,
    /// Card indices per depth column, sorted by y.
    columns: Vec<Vec<usize>>,
    /// Edges leaving each column, sorted by `y_min`, plus the widest span for the binary-search lower bound.
    edge_columns: Vec<(Vec<EdgeSpan>, f32)>,
    index: HashMap<String, usize>,
}

impl TreeLayout {
    pub fn card(&self, id: &str) -> Option<&CardPos> {
        self.index.get(id).map(|&i| &self.cards[i])
    }

    pub fn edge_count(&self) -> usize {
        self.edge_columns.iter().map(|(edges, _)| edges.len()).sum()
    }
}

pub fn layout_tree(nodes: &[TreeNodeInput], metrics: TreeMetrics) -> TreeLayout {
    let index_of: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut roots = Vec::new();
    for (i, node) in nodes.iter().enumerate() {
        match node
            .parent_id
            .as_deref()
            .and_then(|p| index_of.get(p).copied())
        {
            Some(parent) => children[parent].push(i),
            None => roots.push(i),
        }
    }
    let by_order = |a: &usize, b: &usize| {
        nodes[*a]
            .order
            .cmp(&nodes[*b].order)
            .then_with(|| nodes[*a].id.cmp(&nodes[*b].id))
    };
    roots.sort_by(by_order);
    for list in &mut children {
        list.sort_by(by_order);
    }

    let mut ys = vec![0.0f32; nodes.len()];
    let mut depths = vec![0usize; nodes.len()];
    let mut parents = vec![None; nodes.len()];
    let mut next_leaf = 0.0f32;
    // Iterative post-order keeps deep trees off the call stack.
    for &root in &roots {
        let mut stack = vec![(root, 0usize, false)];
        while let Some((node, depth, visited)) = stack.pop() {
            depths[node] = depth;
            if visited || children[node].is_empty() {
                ys[node] = if children[node].is_empty() {
                    let y = next_leaf;
                    next_leaf += metrics.sibling_pitch;
                    y
                } else {
                    let first = children[node][0];
                    let last = children[node][children[node].len() - 1];
                    (ys[first] + ys[last]) / 2.0
                };
                continue;
            }
            stack.push((node, depth, true));
            for &child in children[node].iter().rev() {
                parents[child] = Some(node);
                stack.push((child, depth + 1, false));
            }
        }
    }

    let mut cards: Vec<CardPos> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| CardPos {
            id: n.id.clone(),
            depth: depths[i],
            rect: Rect::new(
                depths[i] as f32 * metrics.column_pitch,
                ys[i],
                metrics.card_w,
                metrics.card_h,
            ),
            state: n.state,
            parent: parents[i],
        })
        .collect();
    let depth_count = depths.iter().copied().max().map_or(0, |d| d + 1);
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); depth_count];
    for (i, card) in cards.iter().enumerate() {
        columns[card.depth].push(i);
    }
    for column in &mut columns {
        column.sort_by(|a, b| cards[*a].rect.y.total_cmp(&cards[*b].rect.y));
    }
    let mut edge_columns: Vec<(Vec<EdgeSpan>, f32)> = vec![(Vec::new(), 0.0); depth_count];
    for (child, card) in cards.iter().enumerate() {
        if let Some(parent) = card.parent {
            let (a, b) = (cards[parent].right_mid().1, card.left_mid().1);
            let (y_min, y_max) = (a.min(b), a.max(b));
            let (edges, widest) = &mut edge_columns[cards[parent].depth];
            edges.push(EdgeSpan {
                parent,
                child,
                y_min,
                y_max,
            });
            *widest = widest.max(y_max - y_min);
        }
    }
    for (edges, _) in &mut edge_columns {
        edges.sort_by(|a, b| a.y_min.total_cmp(&b.y_min));
    }
    let world = cards.iter().fold(None::<Rect>, |acc, c| {
        Some(match acc {
            None => c.rect,
            Some(r) => {
                let x = r.x.min(c.rect.x);
                let y = r.y.min(c.rect.y);
                Rect::new(
                    x,
                    y,
                    r.right().max(c.rect.right()) - x,
                    r.bottom().max(c.rect.bottom()) - y,
                )
            }
        })
    });
    let index = cards
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.clone(), i))
        .collect();
    cards.shrink_to_fit();
    TreeLayout {
        cards,
        world: world.unwrap_or_default(),
        metrics,
        columns,
        edge_columns,
        index,
    }
}

/// Pan is the world point at the viewport's top-left; zoom scales world → screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub pan: (f32, f32),
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan: (0.0, 0.0),
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub fn world_to_screen(&self, p: (f32, f32)) -> (f32, f32) {
        (
            (p.0 - self.pan.0) * self.zoom,
            (p.1 - self.pan.1) * self.zoom,
        )
    }

    /// The single inverse transform used for all pointer hit-testing.
    pub fn screen_to_world(&self, p: (f32, f32)) -> (f32, f32) {
        (p.0 / self.zoom + self.pan.0, p.1 / self.zoom + self.pan.1)
    }

    pub fn visible_world(&self, viewport_w: f32, viewport_h: f32) -> Rect {
        Rect::new(
            self.pan.0,
            self.pan.1,
            viewport_w / self.zoom,
            viewport_h / self.zoom,
        )
    }

    /// Zooms around a screen-space anchor so the world point under it stays put.
    pub fn zoom_at(&mut self, anchor: (f32, f32), zoom: f32) {
        let world = self.screen_to_world(anchor);
        self.zoom = zoom.clamp(0.1, 4.0);
        self.pan = (
            world.0 - anchor.0 / self.zoom,
            world.1 - anchor.1 / self.zoom,
        );
    }
}

/// Expands the visible world rect by 50% of its width and height on each side.
pub fn cull_rect(visible: Rect) -> Rect {
    Rect::new(
        visible.x - visible.w * 0.5,
        visible.y - visible.h * 0.5,
        visible.w * 2.0,
        visible.h * 2.0,
    )
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VisibleSet {
    pub cards: Vec<usize>,
    pub edges: Vec<(usize, usize)>,
    /// Cards and edges inspected: proves O(visible) work, never a full-graph scan.
    pub visited: usize,
}

/// Queries sorted column intervals for cards and conservative edge bounds inside the culled rect.
pub fn cull(layout: &TreeLayout, camera: &Camera, viewport_w: f32, viewport_h: f32) -> VisibleSet {
    let area = cull_rect(camera.visible_world(viewport_w, viewport_h));
    let m = layout.metrics;
    let mut out = VisibleSet::default();
    let first_col = ((area.x - m.card_w) / m.column_pitch).floor().max(0.0) as usize;
    let last_col = (area.right() / m.column_pitch).ceil().max(0.0) as usize;
    for depth in first_col..=last_col.min(layout.columns.len().saturating_sub(1)) {
        if layout.columns.is_empty() {
            break;
        }
        let column = &layout.columns[depth];
        let x = depth as f32 * m.column_pitch;
        if x + m.card_w >= area.x && x <= area.right() {
            let start = column.partition_point(|&i| layout.cards[i].rect.bottom() < area.y);
            for &i in &column[start..] {
                out.visited += 1;
                if layout.cards[i].rect.y > area.bottom() {
                    break;
                }
                out.cards.push(i);
            }
        }
        let edge_x0 = x + m.card_w;
        let edge_x1 = (depth + 1) as f32 * m.column_pitch;
        if edge_x1 < area.x || edge_x0 > area.right() {
            continue;
        }
        let (edges, widest) = &layout.edge_columns[depth];
        let start = edges.partition_point(|e| e.y_min < area.y - widest);
        for edge in &edges[start..] {
            out.visited += 1;
            if edge.y_min > area.bottom() {
                break;
            }
            if edge.y_max >= area.y {
                out.edges.push((edge.parent, edge.child));
            }
        }
    }
    out
}

/// Card detail tier chosen by zoom without changing world bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lod {
    Full,
    Compact,
    Micro,
}

pub fn lod_for_zoom(zoom: f32) -> Lod {
    if zoom >= 0.75 {
        Lod::Full
    } else if zoom >= 0.45 {
        Lod::Compact
    } else {
        Lod::Micro
    }
}

/// Cubic Bézier for a right-midpoint `a` to left-midpoint `b`: controls (midX, ay) and (midX, by).
pub fn edge_curve(a: (f32, f32), b: (f32, f32)) -> [(f32, f32); 4] {
    let mid_x = (a.0 + b.0) / 2.0;
    [a, (mid_x, a.1), (mid_x, b.1), b]
}

pub const MINIMAP_GRID_MAX: usize = 16;
pub const MINIMAP_BUCKETS_MAX: usize = MINIMAP_GRID_MAX * MINIMAP_GRID_MAX;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bucket {
    pub counts: [u32; 7],
}

impl Bucket {
    pub fn total(&self) -> u32 {
        self.counts.iter().sum()
    }

    /// The most urgent state present, for painting one block per bucket.
    pub fn dominant(&self) -> Option<AgentState> {
        const PRIORITY: [AgentState; 7] = [
            AgentState::NeedsYou,
            AgentState::Failed,
            AgentState::Running,
            AgentState::Waiting,
            AgentState::Queued,
            AgentState::Stopped,
            AgentState::Done,
        ];
        PRIORITY.into_iter().find(|s| self.counts[s.index()] > 0)
    }
}

/// Resolution-bounded minimap occupancy; camera movement never touches it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MinimapCache {
    pub cols: usize,
    pub rows: usize,
    pub buckets: Vec<Bucket>,
    /// Bounded deduplicated `(parent_bucket, child_bucket)` links for the LR silhouette.
    pub links: Vec<(u16, u16)>,
    pub world: Rect,
    topology_revision: Option<u64>,
    state_revision: Option<u64>,
    /// Bucket index per card, so state changes recount without re-projecting geometry.
    card_buckets: Vec<usize>,
    pub rebuilds: u64,
    pub recounts: u64,
}

impl MinimapCache {
    /// Rebuilds geometry only on topology change and recounts only on state change; returns whether anything changed.
    pub fn sync(
        &mut self,
        layout: &TreeLayout,
        topology_revision: u64,
        state_revision: u64,
    ) -> bool {
        if self.topology_revision != Some(topology_revision) {
            self.rebuild(layout);
            self.topology_revision = Some(topology_revision);
            self.state_revision = Some(state_revision);
            return true;
        }
        if self.state_revision != Some(state_revision) {
            self.recount(layout);
            self.state_revision = Some(state_revision);
            return true;
        }
        false
    }

    fn rebuild(&mut self, layout: &TreeLayout) {
        self.rebuilds += 1;
        self.world = layout.world;
        let aspect = if layout.world.h > 0.0 {
            layout.world.w / layout.world.h
        } else {
            1.0
        };
        let (cols, rows) = if aspect >= 1.0 {
            (
                MINIMAP_GRID_MAX,
                ((MINIMAP_GRID_MAX as f32 / aspect).ceil() as usize).clamp(1, MINIMAP_GRID_MAX),
            )
        } else {
            (
                ((MINIMAP_GRID_MAX as f32 * aspect).ceil() as usize).clamp(1, MINIMAP_GRID_MAX),
                MINIMAP_GRID_MAX,
            )
        };
        self.cols = cols;
        self.rows = rows;
        let world = self.world;
        self.card_buckets = layout
            .cards
            .iter()
            .map(|card| {
                let cx = card.rect.x + card.rect.w / 2.0;
                let cy = card.rect.y + card.rect.h / 2.0;
                let col = bucket_coord(cx, world.x, world.w, cols);
                let row = bucket_coord(cy, world.y, world.h, rows);
                row * cols + col
            })
            .collect();
        self.links.clear();
        for (idx, card) in layout.cards.iter().enumerate() {
            if let Some(parent) = card.parent {
                let pb = self.card_buckets[parent] as u16;
                let cb = self.card_buckets[idx] as u16;
                if pb != cb {
                    self.links.push((pb, cb));
                }
            }
        }
        self.links.sort_unstable();
        self.links.dedup();
        self.links.truncate(MINIMAP_BUCKETS_MAX);
        self.fill_counts(layout);
    }

    fn recount(&mut self, layout: &TreeLayout) {
        self.recounts += 1;
        self.fill_counts(layout);
    }

    fn fill_counts(&mut self, layout: &TreeLayout) {
        self.buckets = vec![Bucket::default(); self.cols * self.rows];
        for (card, &bucket) in layout.cards.iter().zip(&self.card_buckets) {
            self.buckets[bucket].counts[card.state.index()] += 1;
        }
    }

    /// The draggable viewport overlay in minimap pixels: exactly one stroked rectangle.
    pub fn viewport_rect(
        &self,
        camera: &Camera,
        viewport_w: f32,
        viewport_h: f32,
        minimap: Rect,
    ) -> Rect {
        if self.world.w <= 0.0 || self.world.h <= 0.0 {
            return Rect::new(minimap.x, minimap.y, 0.0, 0.0);
        }
        let visible = camera.visible_world(viewport_w, viewport_h);
        let sx = minimap.w / self.world.w;
        let sy = minimap.h / self.world.h;
        Rect::new(
            minimap.x + (visible.x - self.world.x) * sx,
            minimap.y + (visible.y - self.world.y) * sy,
            visible.w * sx,
            visible.h * sy,
        )
    }
}

fn bucket_coord(value: f32, origin: f32, extent: f32, count: usize) -> usize {
    if extent <= 0.0 {
        return 0;
    }
    (((value - origin) / extent * count as f32) as usize).min(count - 1)
}

/// The four line segments of a viewport rectangle, the only per-camera minimap paint.
pub fn rect_outline(r: Rect) -> [((f32, f32), (f32, f32)); 4] {
    [
        ((r.x, r.y), (r.right(), r.y)),
        ((r.right(), r.y), (r.right(), r.bottom())),
        ((r.right(), r.bottom()), (r.x, r.bottom())),
        ((r.x, r.bottom()), (r.x, r.y)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broad(n: usize) -> Vec<TreeNodeInput> {
        let mut nodes = vec![TreeNodeInput {
            id: "root".into(),
            parent_id: None,
            order: 0,
            state: AgentState::Running,
        }];
        for i in 0..n {
            let parent = if i < 20 {
                "root".to_owned()
            } else {
                format!("n{}", i % 20)
            };
            nodes.push(TreeNodeInput {
                id: format!("n{i}"),
                parent_id: Some(parent),
                order: i as u64,
                state: AgentState::ALL[i % 7],
            });
        }
        nodes
    }

    #[test]
    fn parents_center_over_child_spans() {
        let nodes = broad(3);
        let layout = layout_tree(&nodes, TreeMetrics::GUIDED);
        let root = layout.card("root").unwrap();
        let first = layout.card("n0").unwrap();
        let last = layout.card("n2").unwrap();
        assert_eq!(root.rect.y, (first.rect.y + last.rect.y) / 2.0);
        assert_eq!(first.rect.x, TreeMetrics::GUIDED.column_pitch);
        assert_eq!(
            last.rect.y - first.rect.y,
            2.0 * TreeMetrics::GUIDED.sibling_pitch
        );
    }

    #[test]
    fn lod_thresholds() {
        assert_eq!(lod_for_zoom(0.44), Lod::Micro);
        assert_eq!(lod_for_zoom(0.45), Lod::Compact);
        assert_eq!(lod_for_zoom(0.74), Lod::Compact);
        assert_eq!(lod_for_zoom(0.75), Lod::Full);
        assert_eq!(lod_for_zoom(1.0), Lod::Full);
    }

    #[test]
    fn bezier_controls_sit_on_the_midline() {
        let c = edge_curve((10.0, 20.0), (110.0, 80.0));
        assert_eq!(c[1], (60.0, 20.0));
        assert_eq!(c[2], (60.0, 80.0));
    }

    #[test]
    fn minimap_is_bounded_and_camera_moves_never_rebuild() {
        let nodes = broad(2_000);
        let layout = layout_tree(&nodes, TreeMetrics::DENSE);
        let mut cache = MinimapCache::default();
        assert!(cache.sync(&layout, 1, 1));
        assert!(cache.buckets.len() <= MINIMAP_BUCKETS_MAX);
        assert_eq!(
            cache.buckets.iter().map(Bucket::total).sum::<u32>() as usize,
            nodes.len()
        );
        let mut camera = Camera::default();
        for step in 0..500 {
            camera.pan = (step as f32 * 7.0, step as f32 * 3.0);
            camera.zoom_at((300.0, 200.0), 0.4 + (step % 10) as f32 * 0.1);
            assert!(!cache.sync(&layout, 1, 1));
            let rect =
                cache.viewport_rect(&camera, 712.0, 790.0, Rect::new(0.0, 0.0, 156.0, 116.0));
            assert_eq!(rect_outline(rect).len(), 4);
        }
        assert_eq!((cache.rebuilds, cache.recounts), (1, 0));
        assert!(cache.sync(&layout, 1, 2));
        assert_eq!((cache.rebuilds, cache.recounts), (1, 1));
        assert!(cache.sync(&layout, 2, 2));
        assert_eq!(cache.rebuilds, 2);
    }

    #[test]
    fn culling_visits_only_the_expanded_viewport() {
        let nodes = broad(2_000);
        let layout = layout_tree(&nodes, TreeMetrics::DENSE);
        let camera = Camera {
            pan: (0.0, 40_000.0),
            zoom: 1.0,
        };
        let visible = cull(&layout, &camera, 712.0, 790.0);
        assert!(!visible.cards.is_empty());
        assert!(visible.visited < 200, "visited {}", visible.visited);
        let area = cull_rect(camera.visible_world(712.0, 790.0));
        for &i in &visible.cards {
            let r = layout.cards[i].rect;
            assert!(r.bottom() >= area.y && r.y <= area.bottom());
        }
    }

    #[test]
    fn crossing_edges_survive_with_both_endpoints_offscreen() {
        let nodes = vec![
            TreeNodeInput {
                id: "a".into(),
                parent_id: None,
                order: 0,
                state: AgentState::Running,
            },
            TreeNodeInput {
                id: "b".into(),
                parent_id: Some("a".into()),
                order: 0,
                state: AgentState::Done,
            },
            TreeNodeInput {
                id: "c".into(),
                parent_id: Some("a".into()),
                order: 1,
                state: AgentState::Done,
            },
        ];
        let metrics = TreeMetrics {
            sibling_pitch: 10_000.0,
            ..TreeMetrics::GUIDED
        };
        let layout = layout_tree(&nodes, metrics);
        let (ax, ay) = layout.card("a").unwrap().right_mid();
        let camera = Camera {
            pan: (ax + 40.0, ay - 20.0),
            zoom: 1.0,
        };
        let visible = cull(&layout, &camera, 40.0, 40.0);
        assert!(visible.cards.is_empty());
        assert_eq!(visible.edges.len(), 2);
    }

    #[test]
    fn zoom_keeps_the_anchor_point_fixed() {
        let mut camera = Camera {
            pan: (100.0, 50.0),
            zoom: 1.0,
        };
        let anchor = (200.0, 120.0);
        let before = camera.screen_to_world(anchor);
        camera.zoom_at(anchor, 0.5);
        let after = camera.screen_to_world(anchor);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3);
    }
}
