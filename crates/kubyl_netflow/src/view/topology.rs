//! The topology (board 18, README "Topology graph"): namespaces or workloads as nodes sized by
//! volume, edges by verdict (forwarded, dropped dashed, no reply) and width by volume.
//! Aggregation and layout run in the background; nodes placed before keep their positions and
//! the fitted view stays put across refreshes (see `kubyl_charts::graph`);
//! nodes are elements (click, double-click, hover), edges are painted on a canvas and hit-tested.
//! Drag pans, the wheel zooms. A click selects (the side panel explains it); a double-click or
//! "Show flows" filters the table to the node or edge.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, Hsla, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, ScrollEvent, SharedString,
    Task, Window, canvas, div, point, prelude::*, px,
};
use kubyl_charts::graph::{self, GraphEdge, GraphNode, Positions, Viewport};
use kubyl_core::actions::OpenView;
use kubyl_core::{ViewKind, ViewRequest};
use kubyl_ui::{
    ActiveColors, Button, Colors, Icon, IconName, KvList, Section, Segment, Segmented, Selectable,
    card, fonts, h_flex, kv_mono, u, v_flex,
};

use super::{NetworkFlowsView, Tab, widgets};
use crate::aggregate::{self, NodeKind, TopoEdge, Topology, Zoom};
use crate::model::Flow;
use crate::service::{FlowService, FlowState};
use crate::settings::NetflowState;

/// Recompute a live graph at most this often.
const EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Node(String),
    /// Source and target node ids.
    Edge(String, String),
}

/// A fitted view and the canvas size it was fitted to.
type FittedView = (Viewport, [f32; 2]);

struct Drag {
    start: gpui::Point<Pixels>,
    pan: [f32; 2],
    moved: bool,
}

pub struct TopologyState {
    pub zoom: Zoom,
    pub graph: Option<Arc<Topology>>,
    /// Layout units, index-aligned with `graph.nodes`.
    pub positions: Vec<[f32; 2]>,
    radii: Vec<f32>,
    /// What fitting keeps in view: the nodes and the tops of their loops.
    fit: (Vec<[f32; 2]>, Vec<f32>),
    /// The fitted view (and the canvas size it was fitted to), kept across refreshes so the
    /// graph doesn't rescale every second. Refitted when something leaves it.
    base: Rc<Cell<Option<FittedView>>>,
    /// Every node's last position, also of nodes gone for now: they come back to their place.
    previous: Positions,
    pub selected: Option<Selection>,
    /// The user's zoom and pan on top of fitting.
    scale: f32,
    pan: [f32; 2],
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    drag: Option<Drag>,
    /// What the graph was computed for, and when.
    key: Option<String>,
    computed: Option<Instant>,
    computing: bool,
    generation: u64,
    task: Option<Task<()>>,
}

impl TopologyState {
    pub fn new(zoom: Zoom) -> Self {
        Self {
            zoom,
            graph: None,
            positions: Vec::new(),
            radii: Vec::new(),
            fit: (Vec::new(), Vec::new()),
            base: Rc::new(Cell::new(None)),
            previous: Positions::new(),
            selected: None,
            scale: 1.0,
            pan: [0.0, 0.0],
            bounds: Rc::new(Cell::new(None)),
            drag: None,
            key: None,
            computed: None,
            computing: false,
            generation: 0,
            task: None,
        }
    }

    /// `6 · 9` (nodes · edges), for the tab.
    pub fn summary(&self) -> Option<String> {
        let graph = self.graph.as_ref()?;
        Some(format!("{} · {}", graph.nodes.len(), graph.edges.len()))
    }

    fn fit(&mut self) {
        self.scale = 1.0;
        self.pan = [0.0, 0.0];
        self.base.set(None);
    }

    /// Layout → view coordinates (inside the canvas).
    fn viewport(&self) -> Option<(Viewport, [f32; 2])> {
        let bounds = self.bounds.get()?;
        let size = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
        let (points, radii) = if self.fit.0.len() >= self.positions.len() && !self.fit.0.is_empty()
        {
            (&self.fit.0, &self.fit.1)
        } else {
            (&self.positions, &self.radii)
        };
        let base = match self.base.get() {
            Some((base, fitted)) if fitted == size && contains(&base, points, radii, size) => base,
            _ => {
                let base = graph::fit(points, radii, size, 40.0, 1.0);
                self.base.set(Some((base, size)));
                base
            }
        };
        let center = [size[0] / 2.0, size[1] / 2.0];
        let scale = base.scale * self.scale;
        let offset = [
            (base.offset[0] - center[0]) * self.scale + center[0] + self.pan[0],
            (base.offset[1] - center[1]) * self.scale + center[1] + self.pan[1],
        ];
        Some((Viewport { scale, offset }, size))
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.graph.as_ref()?.nodes.iter().position(|n| n.id == id)
    }
}

/// Whether every card (as wide as its radius) is inside the view `base` maps to.
fn contains(base: &Viewport, points: &[[f32; 2]], radii: &[f32], size: [f32; 2]) -> bool {
    points.iter().zip(radii).all(|(&p, &r)| {
        let [x, y] = base.apply(p);
        let r = r * base.scale;
        let label = CARD_HALF_HEIGHT * base.scale;
        x - r >= 0.0 && y - r >= 0.0 && x + r <= size[0] && y + r + label <= size[1]
    })
}

/// How much a node card scales with the view: with it, but never below a size whose text is
/// readable (a big graph's cards may then overlap until zoomed in).
fn card_scale(scale: f32) -> f32 {
    scale.max(0.8)
}

/// How much of a card's half width the layout keeps free around it.
const LAYOUT_SHARE: f32 = 0.8;

/// Half the height of a node card (layout units).
const CARD_HALF_HEIGHT: f32 = 22.0;

/// Half the width of a node card (layout units), by its label and second line: also the radius
/// the layout keeps free around the node.
fn half_width(node: &aggregate::TopoNode, bytes_only: bool, zoom: Zoom) -> f32 {
    let label = node.label.chars().count().min(30) as f32 * 7.4;
    let sub = card_sub(node, bytes_only, zoom).chars().count().min(40) as f32 * 6.2;
    (label.max(sub) + 50.0).clamp(130.0, 280.0) / 2.0
}

/// A node card's second line: `1,883 flows · 12 blocked`.
fn card_sub(node: &aggregate::TopoNode, bytes_only: bool, zoom: Zoom) -> String {
    let mut sub = if bytes_only {
        widgets::bytes(node.bytes)
    } else {
        widgets::plural(node.flows as usize, "flow", "flows")
    };
    if node.blocked > 0 {
        sub.push_str(&format!(" · {} blocked", compact(node.blocked)));
    }
    if let (NodeKind::Workload, Some(ns)) = (node.kind, &node.namespace)
        && zoom == Zoom::Namespaces
    {
        sub = format!("{ns} · {sub}");
    }
    sub
}

/// Distance from a card's center to its border along the unit vector `dir`.
fn extent(half: [f32; 2], dir: [f32; 2]) -> f32 {
    let x = if dir[0].abs() > 1e-4 {
        half[0] / dir[0].abs()
    } else {
        f32::INFINITY
    };
    let y = if dir[1].abs() > 1e-4 {
        half[1] / dir[1].abs()
    } else {
        f32::INFINITY
    };
    x.min(y)
}

fn volume(topology: &Topology, flows: u64, bytes: u64) -> u64 {
    if topology.bytes_only { bytes } else { flows }
}

/// Aggregates and lays out off the UI thread.
fn compute(topology: Topology, zoom: Zoom, previous: Positions) -> Layout {
    let radii: Vec<f32> = topology
        .nodes
        .iter()
        .map(|n| half_width(n, topology.bytes_only, zoom))
        .collect();
    let max_edge = topology
        .edges
        .iter()
        .map(|e| volume(&topology, e.flows, e.bytes))
        .max()
        .unwrap_or(1)
        .max(1);
    let nodes: Vec<GraphNode> = topology
        .nodes
        .iter()
        .zip(&radii)
        .map(|(n, r)| GraphNode {
            id: n.id.clone(),
            // Cards are wide and flat: spacing them by their full half width spreads the graph
            // (and shrinks it when fitted) more than they need.
            radius: *r * LAYOUT_SHARE,
        })
        .collect();
    let edges: Vec<GraphEdge> = topology
        .edges
        .iter()
        .map(|e| GraphEdge {
            source: e.source,
            target: e.target,
            weight: ((1 + volume(&topology, e.flows, e.bytes)) as f32).ln()
                / ((1 + max_edge) as f32).ln(),
        })
        .collect();
    // At workload zoom, each namespace's workloads are laid out together (their box).
    let mut positions: Vec<[f32; 2]> = match zoom {
        Zoom::Namespaces => graph::layout(&nodes, &edges, &previous),
        Zoom::Workloads => {
            let groups: Vec<Option<String>> =
                topology.nodes.iter().map(|n| n.namespace.clone()).collect();
            graph::layout_grouped(&nodes, &edges, &groups, &previous)
        }
    };
    // The force layout spaces circles as wide as the cards: pulled together (around the
    // middle) and then pushed apart only where cards overlap, the graph gets compact. The
    // layout's own positions are kept for the next run, so the pull never compounds.
    let raw = positions.clone();
    let center = middle(&positions);
    for p in &mut positions {
        *p = [
            center[0] + (p[0] - center[0]) * PULL,
            center[1] + (p[1] - center[1]) * PULL,
        ];
    }
    separate(&mut positions, &radii);
    (topology, positions, radii, raw)
}

/// A finished layout: the graph, card positions, card half widths, and the force layout's own
/// positions (kept for the next run).
type Layout = (Topology, Vec<[f32; 2]>, Vec<f32>, Vec<[f32; 2]>);

/// How much closer the cards get than the force layout put them.
const PULL: f32 = 0.55;

/// Pushes overlapping cards apart: the layout spaces circles, and cards are wide and flat.
/// Moves along the axis that overlaps less, half each.
fn separate(positions: &mut [[f32; 2]], half_widths: &[f32]) {
    const GAP_X: f32 = 16.0;
    const GAP_Y: f32 = 14.0;
    for _ in 0..60 {
        let mut moved = false;
        for i in 0..positions.len() {
            for j in i + 1..positions.len() {
                let (a, b) = (positions[i], positions[j]);
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let need_x = half_widths[i] + half_widths[j] + GAP_X;
                let need_y = 2.0 * CARD_HALF_HEIGHT + GAP_Y;
                let (over_x, over_y) = (need_x - dx.abs(), need_y - dy.abs());
                if over_x <= 0.0 || over_y <= 0.0 {
                    continue;
                }
                moved = true;
                // Same spot: split them vertically.
                let sign = |d: f32, k: usize| {
                    if d.abs() > 1e-3 {
                        d.signum()
                    } else if k.is_multiple_of(2) {
                        1.0
                    } else {
                        -1.0
                    }
                };
                if over_y <= over_x {
                    let push = over_y / 2.0 * sign(dy, i);
                    positions[i][1] -= push;
                    positions[j][1] += push;
                } else {
                    let push = over_x / 2.0 * sign(dx, i);
                    positions[i][0] -= push;
                    positions[j][0] += push;
                }
            }
        }
        if !moved {
            break;
        }
    }
}

impl NetworkFlowsView {
    /// Recomputes the graph when its inputs changed (at most once a second while live).
    fn refresh_topology(&mut self, state: &FlowState, cx: &mut Context<Self>) {
        let FlowState::Ready { capabilities, .. } = state else {
            return;
        };
        let zoom = self.topology.zoom;
        let filter = self.effective_filter();
        let window = self.window.duration();
        if !capabilities.single_flows && capabilities.graph_from_metrics {
            // NetObserv without Loki: the backend's metrics.
            let Some(service) = FlowService::global(cx) else {
                return;
            };
            let cluster = self.cluster.clone();
            let graph = service.update(cx, |s, cx| {
                s.metrics_graph(&cluster, zoom, window, &filter, cx)
            });
            let Some(topology) = graph.and_then(|g| g.topology) else {
                return;
            };
            let key = format!("metrics|{:p}", Arc::as_ptr(&topology));
            if self.topology.key.as_deref() != Some(&key) && !self.topology.computing {
                self.start_layout((*topology).clone(), key, cx);
            }
            return;
        }
        // Paused, the graph holds still too: what arrived since waits with the table's rows.
        let waiting = if self.paused {
            0
        } else {
            self.rows.pending.len()
        };
        let newest = if self.paused {
            None
        } else {
            self.rows.pending.front()
        }
        .or(self.rows.shown.front())
        .copied()
        .unwrap_or(0);
        let revision = newest ^ ((self.rows.shown.len() + waiting) as u64) << 32;
        let key = format!(
            "{}|{}|{}|{revision}",
            zoom.key(),
            filter.canonical(),
            window.as_secs()
        );
        let base = format!("{}|{}|{}", zoom.key(), filter.canonical(), window.as_secs());
        if self.topology.key.as_deref() == Some(&key) || self.topology.computing {
            return;
        }
        let same_inputs = self
            .topology
            .key
            .as_deref()
            .is_some_and(|k| k.starts_with(&base));
        if same_inputs && self.topology.computed.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        let Some(service) = FlowService::global(cx) else {
            return;
        };
        let flows: Vec<Arc<Flow>> = {
            let service = service.read(cx);
            let Some(stream) = service.stream(&self.cluster, &self.pushed) else {
                return;
            };
            self.rows
                .pending
                .iter()
                .take(waiting)
                .chain(self.rows.shown.iter())
                .filter_map(|seq| stream.buffer.get(*seq).cloned())
                .collect()
        };
        self.topology.computing = true;
        self.topology.generation += 1;
        let generation = self.topology.generation;
        let previous = self.topology.previous.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let topology = aggregate::aggregate(
                        flows.iter().map(|f| f.as_ref()),
                        zoom,
                        aggregate::NODE_LIMIT,
                    );
                    compute(topology, zoom, previous)
                })
                .await;
            this.update(cx, |this, cx| {
                this.finish_layout(generation, key, result, cx)
            })
            .ok();
        });
        self.topology.task = Some(task);
    }

    fn start_layout(&mut self, topology: Topology, key: String, cx: &mut Context<Self>) {
        self.topology.computing = true;
        self.topology.generation += 1;
        let generation = self.topology.generation;
        let zoom = self.topology.zoom;
        let previous = self.topology.previous.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { compute(topology, zoom, previous) })
                .await;
            this.update(cx, |this, cx| {
                this.finish_layout(generation, key, result, cx)
            })
            .ok();
        });
        self.topology.task = Some(task);
    }

    fn finish_layout(
        &mut self,
        generation: u64,
        key: String,
        (topology, positions, radii, raw): Layout,
        cx: &mut Context<Self>,
    ) {
        if self.topology.generation != generation {
            return;
        }
        self.topology.computing = false;
        self.topology.computed = Some(Instant::now());
        self.topology.key = Some(key);
        // Workloads come and go; don't remember them forever.
        if self.topology.previous.len() > 4096 {
            self.topology.previous.clear();
        }
        self.topology.previous.extend(
            topology
                .nodes
                .iter()
                .zip(&raw)
                .map(|(n, p)| (n.id.clone(), *p)),
        );
        // Loops and their labels need room when fitting: their tops join the nodes.
        let center = middle(&positions);
        let mut fit_points = positions.clone();
        let mut fit_radii = radii.clone();
        for edge in topology.edges.iter().filter(|e| e.source == e.target) {
            let (Some(&p), Some(&r)) = (positions.get(edge.source), radii.get(edge.source)) else {
                continue;
            };
            let out = loop_angle(p, center);
            let reach = r * LOOP_REACH * 0.75 + LOOP_EXTRA;
            fit_points.push([p[0] + reach * out.cos(), p[1] + reach * out.sin()]);
            fit_radii.push(26.0);
        }
        self.topology.fit = (fit_points, fit_radii);
        self.topology.positions = positions;
        self.topology.radii = radii;
        self.topology.graph = Some(Arc::new(topology));
        cx.notify();
    }

    pub(crate) fn set_zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if self.topology.zoom == zoom {
            return;
        }
        self.topology.zoom = zoom;
        self.topology.key = None;
        self.topology.selected = None;
        self.topology.fit();
        kubyl_settings::State::update::<NetflowState>(cx, |s| s.zoom = zoom.key().into());
        cx.notify();
    }

    pub(crate) fn fit_graph(&mut self, cx: &mut Context<Self>) {
        self.topology.fit();
        cx.notify();
    }

    /// Filters the table to a node or edge and shows it.
    pub(crate) fn show_selection_flows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(graph) = self.topology.graph.clone() else {
            return;
        };
        let term = match &self.topology.selected {
            Some(Selection::Node(id)) => graph
                .nodes
                .iter()
                .find(|n| &n.id == id)
                .map(|n| n.filter.clone()),
            Some(Selection::Edge(a, b)) => {
                let side = |id: &str, prefix: &str| {
                    graph
                        .nodes
                        .iter()
                        .find(|n| n.id == id)
                        .map(|n| format!("{prefix}{}", n.filter))
                };
                match (side(a, "src."), side(b, "dst.")) {
                    (Some(a), Some(b)) => Some(format!("{a} {b}")),
                    _ => None,
                }
            }
            None => None,
        };
        if let Some(term) = term {
            self.add_term(&term, cx);
            self.set_tab(Tab::Flows, window, cx);
        }
    }

    fn select(&mut self, selection: Option<Selection>, cx: &mut Context<Self>) {
        self.topology.selected = selection;
        cx.notify();
    }

    /// Selects the next (`delta` 1) or previous (-1) node, busiest first, or connection,
    /// blocked first.
    pub(crate) fn step_graph(&mut self, edges: bool, delta: isize, cx: &mut Context<Self>) {
        let Some(graph) = self.topology.graph.clone() else {
            return;
        };
        let order: Vec<Selection> = if edges {
            let mut list: Vec<&TopoEdge> = graph.edges.iter().collect();
            list.sort_by(|a, b| {
                b.blocked()
                    .cmp(&a.blocked())
                    .then(b.flows.cmp(&a.flows))
                    .then(b.bytes.cmp(&a.bytes))
            });
            list.iter()
                .map(|e| {
                    Selection::Edge(
                        graph.nodes[e.source].id.clone(),
                        graph.nodes[e.target].id.clone(),
                    )
                })
                .collect()
        } else {
            let mut list: Vec<&aggregate::TopoNode> = graph.nodes.iter().collect();
            list.sort_by(|a, b| {
                b.flows
                    .cmp(&a.flows)
                    .then(b.bytes.cmp(&a.bytes))
                    .then(a.id.cmp(&b.id))
            });
            list.iter().map(|n| Selection::Node(n.id.clone())).collect()
        };
        if order.is_empty() {
            return;
        }
        let len = order.len() as isize;
        let next = match order
            .iter()
            .position(|s| Some(s) == self.topology.selected.as_ref())
        {
            Some(at) => (at as isize + delta).rem_euclid(len),
            None if delta < 0 => len - 1,
            None => 0,
        };
        self.select(Some(order[next as usize].clone()), cx);
    }

    /// The edge under a point (view coordinates), if any.
    fn edge_at(&self, at: [f32; 2]) -> Option<Selection> {
        let graph = self.topology.graph.as_ref()?;
        let (viewport, _) = self.topology.viewport()?;
        let mut best: Option<(f32, usize)> = None;
        let pairs = edge_pairs(graph);
        for (i, edge) in graph.edges.iter().enumerate() {
            for curve in curves(graph, &pairs, edge) {
                let (from, ctrl, to) = geometry(&self.topology, &viewport, edge, curve.bend)?;
                for step in 0..=20 {
                    let t = step as f32 / 20.0;
                    let x =
                        (1.0 - t).powi(2) * from[0] + 2.0 * (1.0 - t) * t * ctrl[0] + t * t * to[0];
                    let y =
                        (1.0 - t).powi(2) * from[1] + 2.0 * (1.0 - t) * t * ctrl[1] + t * t * to[1];
                    let d = ((x - at[0]).powi(2) + (y - at[1]).powi(2)).sqrt();
                    if d < 7.0 && best.is_none_or(|(b, _)| d < b) {
                        best = Some((d, i));
                    }
                }
            }
        }
        let (_, i) = best?;
        let edge = &graph.edges[i];
        Some(Selection::Edge(
            graph.nodes[edge.source].id.clone(),
            graph.nodes[edge.target].id.clone(),
        ))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum CurveKind {
    Forwarded,
    Dropped,
    NoReply,
}

struct Curve {
    kind: CurveKind,
    volume: u64,
    bend: f32,
}

/// The (source, target) pairs of a graph's edges, to find edges with a reverse in O(1): the
/// paint, labels and hit tests go through every edge.
fn edge_pairs(graph: &Topology) -> std::collections::HashSet<(usize, usize)> {
    graph.edges.iter().map(|e| (e.source, e.target)).collect()
}

/// The strokes of an edge: forwarded, dropped and unanswered traffic bend apart.
fn curves(
    graph: &Topology,
    pairs: &std::collections::HashSet<(usize, usize)>,
    edge: &TopoEdge,
) -> Vec<Curve> {
    let reverse = pairs.contains(&(edge.target, edge.source));
    let base = if reverse { 14.0 } else { 0.0 };
    let share = |count: u64| -> u64 {
        if graph.bytes_only || edge.flows == 0 {
            edge.bytes
        } else {
            count
        }
    };
    let mut out = Vec::new();
    if edge.forwarded > 0 {
        out.push(Curve {
            kind: CurveKind::Forwarded,
            volume: share(edge.forwarded),
            bend: base,
        });
    }
    if edge.dropped > 0 {
        out.push(Curve {
            kind: CurveKind::Dropped,
            volume: share(edge.dropped),
            bend: base + if edge.forwarded > 0 { 22.0 } else { 0.0 },
        });
    }
    if edge.no_reply > 0 {
        out.push(Curve {
            kind: CurveKind::NoReply,
            volume: share(edge.no_reply),
            bend: base
                + if edge.forwarded > 0 || edge.dropped > 0 {
                    -22.0
                } else {
                    0.0
                },
        });
    }
    out
}

/// How far a loop's control point reaches: this many radii plus a constant (view pixels).
const LOOP_REACH: f32 = 1.9;
const LOOP_EXTRA: f32 = 24.0;

/// The middle of a layout.
fn middle(positions: &[[f32; 2]]) -> [f32; 2] {
    let count = positions.len().max(1) as f32;
    positions.iter().fold([0.0, 0.0], |acc, p| {
        [acc[0] + p[0] / count, acc[1] + p[1] / count]
    })
}

/// Where a node's loop points: away from the middle of the graph, where the other nodes are,
/// and never into the label under the node. The same in layout and view coordinates.
fn loop_angle(node: [f32; 2], middle: [f32; 2]) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI, TAU};
    let (dx, dy) = (node[0] - middle[0], node[1] - middle[1]);
    let out = if dx.abs() + dy.abs() < 1.0 {
        -FRAC_PI_2
    } else {
        dy.atan2(dx)
    };
    let off = (out - FRAC_PI_2 + PI).rem_euclid(TAU) - PI;
    if off.abs() < 1.3 {
        FRAC_PI_2 + 1.3 * off.signum()
    } else {
        out
    }
}

/// Start, control and end point of a curve, from the source's rim to the target's. Traffic
/// inside a node (a namespace talking to itself) loops above it.
fn geometry(
    state: &TopologyState,
    viewport: &Viewport,
    edge: &TopoEdge,
    bend: f32,
) -> Option<([f32; 2], [f32; 2], [f32; 2])> {
    let a = viewport.apply(*state.positions.get(edge.source)?);
    let b = viewport.apply(*state.positions.get(edge.target)?);
    let half = |i: usize| {
        [
            state.radii.get(i).copied().unwrap_or(65.0) * card_scale(viewport.scale),
            CARD_HALF_HEIGHT * card_scale(viewport.scale),
        ]
    };
    let (ha, hb) = (half(edge.source), half(edge.target));
    if edge.source == edge.target {
        let middle = viewport.apply(middle(&state.positions));
        let out = loop_angle(a, middle);
        let rim = |angle: f32, extra: f32| {
            let dir = [angle.cos(), angle.sin()];
            let r = extent(hb, dir) + extra;
            [a[0] + r * dir[0], a[1] + r * dir[1]]
        };
        let from = rim(out - 0.35, 0.0);
        // Arrow heads sit a little off the rim, as on other edges.
        let to = rim(out + 0.35, 3.0);
        let reach = extent(hb, [out.cos(), out.sin()]) + LOOP_EXTRA * 2.0 + bend.abs();
        let ctrl = [a[0] + reach * out.cos(), a[1] + reach * out.sin()];
        return Some((from, ctrl, to));
    }
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = (dx * dx + dy * dy).sqrt().max(1.0);
    let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    let ctrl = [mid[0] - dy / length * bend, mid[1] + dx / length * bend];
    let (sx, sy) = (ctrl[0] - a[0], ctrl[1] - a[1]);
    let sl = (sx * sx + sy * sy).sqrt().max(1.0);
    let ra = extent(ha, [sx / sl, sy / sl]);
    let start = [a[0] + sx / sl * ra, a[1] + sy / sl * ra];
    let (tx, ty) = (b[0] - ctrl[0], b[1] - ctrl[1]);
    let tl = (tx * tx + ty * ty).sqrt().max(1.0);
    let r = extent(hb, [tx / tl, ty / tl]);
    let end = [b[0] - tx / tl * (r + 3.0), b[1] - ty / tl * (r + 3.0)];
    Some((start, ctrl, end))
}

/// `1.2k`.
fn compact(value: u64) -> String {
    match value {
        v if v >= 1_000_000 => format!("{:.1}M", v as f64 / 1e6),
        v if v >= 10_000 => format!("{:.0}k", v as f64 / 1e3),
        v if v >= 1_000 => format!("{:.1}k", v as f64 / 1e3),
        v => v.to_string(),
    }
}

pub(super) fn render(
    view: &mut NetworkFlowsView,
    state: &FlowState,
    window: &mut Window,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let _ = window;
    view.refresh_topology(state, cx);
    let colors = cx.colors().clone();
    let notice = match state {
        FlowState::Ready { capabilities, .. } => {
            super::table::no_single_flows(state, capabilities, &colors)
        }
        _ => None,
    };
    let canvas = graph_canvas(view, &colors, cx);
    let panel = side_panel(view, &colors, cx);
    v_flex()
        .size_full()
        .children(notice)
        .child(
            div()
                .key_context(super::GRAPH_CONTEXT)
                .track_focus(&view.graph_focus)
                .flex()
                .flex_1()
                .min_h_0()
                .gap(u(12.0))
                .px(u(14.0))
                .pb(u(14.0))
                .child(canvas)
                .children(panel),
        )
        .into_any_element()
}

/// What sits on the canvas: the zoom switch and summary (top left), fit and zoom buttons (top
/// right), the legend (bottom left).
fn controls(
    view: &NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> Vec<AnyElement> {
    let segment = |zoom: Zoom, label: &'static str, cx: &mut Context<NetworkFlowsView>| {
        Segment::new(label, label)
            .selected(view.topology.zoom == zoom)
            .on_click(cx.listener(move |this, _, _, cx| this.set_zoom(zoom, cx)))
    };
    let summary = match &view.topology.graph {
        Some(graph) => {
            let kind = match view.topology.zoom {
                Zoom::Namespaces => ("namespace", "namespaces"),
                Zoom::Workloads => ("workload", "workloads"),
            };
            let named = graph
                .nodes
                .iter()
                .filter(|n| matches!(n.kind, NodeKind::Namespace | NodeKind::Workload))
                .count();
            let mut text = format!(
                "{} · {}",
                widgets::plural(named, kind.0, kind.1),
                widgets::plural(graph.edges.len(), "edge", "edges")
            );
            if graph.folded > 0 {
                text.push_str(&format!(" · {} folded", widgets::count(graph.folded)));
            }
            if graph.bytes_only {
                text.push_str(" · bytes from metrics");
            }
            text
        }
        None if view.topology.computing => "Laying out…".into(),
        None => String::new(),
    };
    let top_left = h_flex()
        .absolute()
        .left(u(12.0))
        .top(u(12.0))
        .gap(u(10.0))
        .text_size(u(12.0))
        .whitespace_nowrap()
        .child(
            Segmented::new()
                .child(segment(Zoom::Namespaces, "Namespaces", cx))
                .child(segment(Zoom::Workloads, "Workloads", cx)),
        )
        .child(
            div()
                .text_size(u(11.5))
                .text_color(colors.text_faint)
                .child(summary),
        );
    let zoom_by = |factor: f32| {
        cx.listener(move |this: &mut NetworkFlowsView, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.topology.scale = (this.topology.scale * factor).clamp(0.2, 5.0);
            cx.notify();
        })
    };
    let top_right = h_flex()
        .absolute()
        .right(u(12.0))
        .top(u(12.0))
        .gap(u(4.0))
        .child(
            Button::new("graph-fit")
                .small()
                .icon(IconName::Maximize)
                .label("Fit")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.fit_graph(cx)
                })),
        )
        .child(
            Button::new("graph-zoom-out")
                .small()
                .icon(IconName::Minus)
                .tooltip("Zoom out")
                .on_click(zoom_by(0.8)),
        )
        .child(
            Button::new("graph-zoom-in")
                .small()
                .icon(IconName::Plus)
                .tooltip("Zoom in")
                .on_click(zoom_by(1.25)),
        );
    let legend = |color: Hsla, dashed: bool, label: &'static str| {
        h_flex()
            .gap(u(6.0))
            .child(if dashed {
                div()
                    .w(u(18.0))
                    .h(u(0.0))
                    .border_t_2()
                    .border_color(color)
                    .border_dashed()
            } else {
                div().w(u(18.0)).h(u(2.0)).bg(color)
            })
            .child(label)
    };
    let bottom_left = h_flex()
        .absolute()
        .left(u(14.0))
        .bottom(u(12.0))
        .gap(u(14.0))
        .text_size(u(11.5))
        .text_color(colors.text_faint)
        .whitespace_nowrap()
        .child(legend(colors.text_faint, false, "forwarded"))
        .child(legend(colors.red, true, "dropped"))
        .child(legend(colors.yellow, false, "no reply"))
        .child(div().child(
            if view.topology.graph.as_ref().is_some_and(|g| g.bytes_only) {
                "line width = bytes"
            } else {
                "line width = flows"
            },
        ));
    vec![
        top_left.into_any_element(),
        top_right.into_any_element(),
        bottom_left.into_any_element(),
    ]
}

fn graph_canvas(
    view: &mut NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> AnyElement {
    let bounds_cell = view.topology.bounds.clone();
    let graph = view.topology.graph.clone();
    let viewport = view.topology.viewport();
    let empty = graph.as_ref().is_none_or(|g| g.nodes.is_empty());
    let mut layer = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .rounded(u(kubyl_ui::sizes::RADIUS_PANEL))
        .border_1()
        .border_color(colors.border_variant)
        .bg(colors.panel);

    // Workloads sit in a frame per namespace, behind the edges.
    if let (Some(graph), Some((viewport, _))) = (graph.as_ref(), viewport)
        && view.topology.zoom == Zoom::Workloads
    {
        let mut boxes: Vec<(String, [f32; 4])> = Vec::new();
        for (i, node) in graph.nodes.iter().enumerate() {
            let (Some(ns), Some(position)) =
                (node.namespace.as_ref(), view.topology.positions.get(i))
            else {
                continue;
            };
            let [x, y] = viewport.apply(*position);
            let hw =
                view.topology.radii.get(i).copied().unwrap_or(65.0) * card_scale(viewport.scale);
            let hh = CARD_HALF_HEIGHT * card_scale(viewport.scale);
            // Room around the card, and for the namespace's name on the frame.
            let half = (hw + 20.0).max(ns.len() as f32 * 3.6 + 24.0);
            let area = [x - half, y - hh - 26.0, x + half, y + hh + 20.0];
            match boxes.iter_mut().find(|(name, _)| name == ns) {
                Some((_, b)) => {
                    *b = [
                        b[0].min(area[0]),
                        b[1].min(area[1]),
                        b[2].max(area[2]),
                        b[3].max(area[3]),
                    ]
                }
                None => boxes.push((ns.clone(), area)),
            }
        }
        for (ns, [x0, y0, x1, y1]) in boxes {
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(x0))
                    .top(px(y0))
                    .w(px(x1 - x0))
                    .h(px(y1 - y0))
                    .rounded(u(14.0))
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border)
                    .bg(colors.accent.opacity(0.035))
                    .child(
                        div()
                            .absolute()
                            .left(u(12.0))
                            .top(u(-9.0))
                            .px(u(6.0))
                            .bg(colors.panel)
                            .whitespace_nowrap()
                            .text_size(u(11.0))
                            .text_color(colors.text_faint)
                            .child(ns),
                    ),
            );
        }
    }

    // The dot grid and the edges.
    let edge_state = {
        let graph = graph.clone();
        let positions = view.topology.positions.clone();
        let radii = view.topology.radii.clone();
        let fit = view.topology.fit.clone();
        let selected = view.topology.selected.clone();
        let colors = colors.clone();
        (graph, positions, radii, fit, selected, colors)
    };
    let base = view.topology.base.clone();
    let scale_cell = view.topology.scale;
    let pan_cell = view.topology.pan;
    layer = layer.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let changed = bounds_cell.get() != Some(bounds);
                bounds_cell.set(Some(bounds));
                if changed {
                    window.refresh();
                }
                let (graph, positions, radii, fit, selected, colors) = &edge_state;
                // `.netc`: a faint dot every 18 px.
                let dot = colors.border_variant;
                let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let mut y = 9.0;
                while y < height {
                    let mut x = 9.0;
                    while x < width {
                        window.paint_quad(gpui::fill(
                            Bounds::new(
                                point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                                gpui::size(px(1.5), px(1.5)),
                            ),
                            dot,
                        ));
                        x += 18.0;
                    }
                    y += 18.0;
                }
                let Some(graph) = graph else {
                    return;
                };
                let state = TopologyState {
                    positions: positions.clone(),
                    radii: radii.clone(),
                    fit: fit.clone(),
                    base: base.clone(),
                    bounds: Rc::new(Cell::new(Some(bounds))),
                    scale: scale_cell,
                    pan: pan_cell,
                    ..TopologyState::new(Zoom::Namespaces)
                };
                let Some((viewport, _)) = state.viewport() else {
                    return;
                };
                let max = graph
                    .edges
                    .iter()
                    .map(|e| if graph.bytes_only { e.bytes } else { e.flows })
                    .max()
                    .unwrap_or(1)
                    .max(1);
                let at = |p: [f32; 2]| point(bounds.origin.x + px(p[0]), bounds.origin.y + px(p[1]));
                let pairs = edge_pairs(graph);
                for edge in &graph.edges {
                    let is_selected = matches!(selected, Some(Selection::Edge(a, b)) if graph.nodes[edge.source].id == *a && graph.nodes[edge.target].id == *b);
                    for curve in curves(graph, &pairs, edge) {
                        let Some((from, ctrl, to)) = geometry(&state, &viewport, edge, curve.bend) else {
                            continue;
                        };
                        let share = ((1 + curve.volume) as f32).ln() / ((1 + max) as f32).ln();
                        let width = 1.25 + 3.5 * share;
                        // The selected connection in the accent, drops dashed red.
                        let color = match curve.kind {
                            _ if is_selected => colors.accent,
                            CurveKind::Forwarded => colors.text_faint.opacity(0.7),
                            CurveKind::Dropped => colors.red,
                            CurveKind::NoReply => colors.yellow,
                        };
                        let mut path = PathBuilder::stroke(px(width));
                        if curve.kind == CurveKind::Dropped {
                            path = path.dash_array(&[px(5.0), px(4.0)]);
                        }
                        path.move_to(at(from));
                        path.curve_to(at(to), at(ctrl));
                        if let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                        // The arrow head.
                        let angle = (to[1] - ctrl[1]).atan2(to[0] - ctrl[0]);
                        let head = 6.0 + width;
                        let mut arrow = PathBuilder::fill();
                        arrow.move_to(at(to));
                        arrow.line_to(at([to[0] - head * (angle - 0.4).cos(), to[1] - head * (angle - 0.4).sin()]));
                        arrow.line_to(at([to[0] - head * (angle + 0.4).cos(), to[1] - head * (angle + 0.4).sin()]));
                        arrow.close();
                        if let Ok(path) = arrow.build() {
                            window.paint_path(path, color);
                        }
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    );

    // Nodes as cards (elements: clicks and hovers for free).
    if let (Some(graph), Some((viewport, _))) = (graph.as_ref(), viewport) {
        let scale = card_scale(viewport.scale);
        for (i, node) in graph.nodes.iter().enumerate() {
            let Some(position) = view.topology.positions.get(i) else {
                continue;
            };
            let [x, y] = viewport.apply(*position);
            let hw = view.topology.radii.get(i).copied().unwrap_or(65.0) * scale;
            let hh = CARD_HALF_HEIGHT * scale;
            let selected = view.topology.selected == Some(Selection::Node(node.id.clone()));
            let id = node.id.clone();
            let icon = match node.kind {
                NodeKind::World => Some(IconName::Globe),
                NodeKind::Host | NodeKind::RemoteNode | NodeKind::KubeApiServer => {
                    Some(IconName::Server)
                }
                NodeKind::Namespace => Some(IconName::Folder),
                NodeKind::Folded => Some(IconName::Layers),
                _ => None,
            };
            let blocked = node.blocked > 0;
            let sub = card_sub(node, graph.bytes_only, view.topology.zoom);
            let status = if blocked { colors.red } else { colors.green };
            let click_id = id.clone();
            let text = (12.0 * scale).clamp(8.0, 12.0);
            layer = layer.child(
                h_flex()
                    .id(SharedString::from(format!("graph-node-{id}")))
                    .absolute()
                    .left(px(x - hw))
                    .top(px(y - hh))
                    .w(px(hw * 2.0))
                    .h(px(hh * 2.0))
                    .px(px((12.0 * scale).max(6.0)))
                    .gap(px((9.0 * scale).max(5.0)))
                    .rounded(px((11.0 * scale).max(6.0)))
                    .bg(colors.elevated)
                    .border_1()
                    .overflow_hidden()
                    .cursor_pointer()
                    .map(|this| {
                        if selected {
                            this.border_color(colors.accent)
                                .shadow(vec![gpui::BoxShadow {
                                    color: colors.accent_soft,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(3.),
                                    inset: false,
                                }])
                        } else {
                            this.border_color(if blocked {
                                colors.red.opacity(0.6)
                            } else {
                                colors.border
                            })
                            .shadow_sm()
                        }
                    })
                    .child(match icon {
                        Some(icon) => Icon::new(icon)
                            .size((12.0 * scale).clamp(9.0, 13.0))
                            .color(if blocked {
                                colors.red
                            } else {
                                colors.text_faint
                            })
                            .into_any_element(),
                        None => div()
                            .flex_none()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(status)
                            .into_any_element(),
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_family(fonts::MONO)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(text))
                                    .text_color(colors.text)
                                    .child(node.label.clone()),
                            )
                            .when(scale >= 0.6, |this| {
                                this.child(
                                    div()
                                        .truncate()
                                        .text_size(px(text - 1.0))
                                        .text_color(colors.text_faint)
                                        .child(sub),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.graph_focus.focus(window, cx);
                        this.select(Some(Selection::Node(click_id.clone())), cx);
                        if event.click_count() == 2 {
                            this.show_selection_flows(window, cx);
                        }
                    })),
            );
        }
        // Blocked and selected connections say what goes over them.
        let pairs = edge_pairs(graph);
        for edge in &graph.edges {
            let is_selected = matches!(&view.topology.selected, Some(Selection::Edge(a, b)) if graph.nodes[edge.source].id == *a && graph.nodes[edge.target].id == *b);
            if edge.blocked() == 0 && !is_selected {
                continue;
            }
            let Some((from, ctrl, to)) = geometry(
                &view.topology,
                &viewport,
                edge,
                curves(graph, &pairs, edge)
                    .iter()
                    .find(|c| c.kind != CurveKind::Forwarded)
                    .map_or(0.0, |c| c.bend),
            ) else {
                continue;
            };
            let mut mid = [
                0.25 * from[0] + 0.5 * ctrl[0] + 0.25 * to[0],
                0.25 * from[1] + 0.5 * ctrl[1] + 0.25 * to[1],
            ];
            // A loop's label sits beyond its top.
            if edge.source == edge.target
                && let Some(center) = view
                    .topology
                    .positions
                    .get(edge.source)
                    .map(|p| viewport.apply(*p))
            {
                let (dx, dy) = (mid[0] - center[0], mid[1] - center[1]);
                let length = (dx * dx + dy * dy).sqrt().max(1.0);
                mid = [
                    mid[0] + dx / length * 16.0,
                    mid[1] + dy / length * 16.0 + 8.0,
                ];
            }
            let (label, color) = if is_selected {
                let volume = if graph.bytes_only {
                    widgets::bytes(edge.bytes)
                } else {
                    format!("{} flows", compact(edge.flows))
                };
                let share = if edge.flows > 0 && edge.blocked() > 0 {
                    format!(
                        " · {:.0} % blocked",
                        edge.blocked() as f64 * 100.0 / edge.flows as f64
                    )
                } else {
                    String::new()
                };
                (format!("{volume}{share}"), colors.accent)
            } else if edge.dropped > 0 {
                (format!("{} dropped", compact(edge.dropped)), colors.red)
            } else {
                (
                    format!("{} no reply", compact(edge.no_reply)),
                    colors.yellow,
                )
            };
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(mid[0] - 80.0))
                    .top(px(mid[1] - 16.0))
                    .w(px(160.0))
                    .flex()
                    .justify_center()
                    .text_size(u(11.0))
                    .text_color(color)
                    .child(label),
            );
        }
    }
    if empty {
        let message = if view.topology.computing || view.scanning {
            "Laying out…"
        } else {
            "No traffic in the window."
        };
        layer = layer.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(colors.text_dim)
                .text_size(u(12.5))
                .child(message),
        );
    }
    layer = layer.children(controls(view, colors, cx));
    layer
        .id("graph-layer")
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.topology.drag = Some(Drag {
                    start: event.position,
                    pan: this.topology.pan,
                    moved: false,
                });
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
            let Some(drag) = &mut this.topology.drag else {
                return;
            };
            if event.pressed_button != Some(MouseButton::Left) {
                this.topology.drag = None;
                return;
            }
            let dx = f32::from(event.position.x - drag.start.x);
            let dy = f32::from(event.position.y - drag.start.y);
            if dx.abs() + dy.abs() > 3.0 {
                drag.moved = true;
            }
            if drag.moved {
                this.topology.pan = [drag.pan[0] + dx, drag.pan[1] + dy];
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                let Some(drag) = this.topology.drag.take() else {
                    return;
                };
                if drag.moved {
                    return;
                }
                // A click on the background: an edge, or nothing.
                let Some(bounds) = this.topology.bounds.get() else {
                    return;
                };
                let at = [
                    f32::from(event.position.x - bounds.origin.x),
                    f32::from(event.position.y - bounds.origin.y),
                ];
                let edge = this.edge_at(at);
                this.graph_focus.focus(window, cx);
                let double = event.click_count == 2;
                this.select(edge, cx);
                if double && this.topology.selected.is_some() {
                    this.show_selection_flows(window, cx);
                }
            }),
        )
        .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
            let Some(bounds) = this.topology.bounds.get() else {
                return;
            };
            let delta = f32::from(event.delta.pixel_delta(window.line_height()).y);
            let factor = (1.0 + delta / 400.0).clamp(0.8, 1.25);
            let old = this.topology.scale;
            let new = (old * factor).clamp(0.2, 5.0);
            // Keep the point under the cursor in place.
            let cursor = [
                f32::from(event.position.x - bounds.origin.x) - f32::from(bounds.size.width) / 2.0,
                f32::from(event.position.y - bounds.origin.y) - f32::from(bounds.size.height) / 2.0,
            ];
            let ratio = new / old;
            this.topology.pan = [
                cursor[0] - (cursor[0] - this.topology.pan[0]) * ratio,
                cursor[1] - (cursor[1] - this.topology.pan[1]) * ratio,
            ];
            this.topology.scale = new;
            cx.notify();
        }))
        .into_any_element()
}

fn side_panel(
    view: &NetworkFlowsView,
    colors: &Colors,
    cx: &mut Context<NetworkFlowsView>,
) -> Option<AnyElement> {
    let graph = view.topology.graph.as_ref()?;
    let selection = view.topology.selected.as_ref()?;
    let weak = cx.entity().downgrade();
    let show = {
        let weak = weak.clone();
        Button::new("graph-show-flows")
            .small()
            .primary()
            .icon(IconName::List)
            .label("Show flows")
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                weak.update(cx, |this, cx| this.show_selection_flows(window, cx))
                    .ok();
            })
    };
    let volume = |flows: u64, bytes: u64| {
        if graph.bytes_only {
            widgets::bytes(bytes)
        } else {
            widgets::plural(flows as usize, "flow", "flows")
        }
    };
    let (title, heading, sections): (&str, AnyElement, Vec<AnyElement>) = match selection {
        Selection::Node(id) => {
            let i = view.topology.index_of(id)?;
            let node = &graph.nodes[i];
            let incoming: Vec<&TopoEdge> = graph
                .edges
                .iter()
                .filter(|e| e.target == i && e.source != i)
                .collect();
            let outgoing: Vec<&TopoEdge> = graph
                .edges
                .iter()
                .filter(|e| e.source == i && e.target != i)
                .collect();
            let inside = graph.edges.iter().find(|e| e.source == i && e.target == i);
            let sum = |edges: &[&TopoEdge]| {
                (
                    edges.iter().map(|e| e.flows).sum::<u64>(),
                    edges.iter().map(|e| e.bytes).sum::<u64>(),
                )
            };
            let (in_flows, in_bytes) = sum(&incoming);
            let (out_flows, out_bytes) = sum(&outgoing);
            let mut rows = KvList::new()
                .label_width(84.0)
                .row(
                    "In",
                    div()
                        .child(format!(
                            "{} · {}",
                            volume(in_flows, in_bytes),
                            widgets::plural(incoming.len(), "peer", "peers")
                        ))
                        .into_any_element(),
                )
                .row(
                    "Out",
                    div()
                        .child(format!(
                            "{} · {}",
                            volume(out_flows, out_bytes),
                            widgets::plural(outgoing.len(), "peer", "peers")
                        ))
                        .into_any_element(),
                );
            if let Some(edge) = inside {
                rows = rows.row(
                    "Inside",
                    div()
                        .child(volume(edge.flows, edge.bytes))
                        .into_any_element(),
                );
            }
            if node.blocked > 0 {
                // The most common reason among the edges that touch it.
                let reason = graph
                    .edges
                    .iter()
                    .filter(|e| e.source == i || e.target == i)
                    .flat_map(|e| e.policies.iter())
                    .max_by_key(|p| p.flows)
                    .map(|p| format!(" · {}", p.text))
                    .unwrap_or_default();
                rows = rows.row(
                    "Blocked",
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(colors.red)
                        .child(format!("{}{reason}", widgets::count(node.blocked as usize)))
                        .into_any_element(),
                );
            }
            let mut peers: Vec<(String, u64, u64)> = incoming
                .iter()
                .map(|e| {
                    (
                        format!("← {}", graph.nodes[e.source].label),
                        e.flows,
                        e.blocked(),
                    )
                })
                .chain(outgoing.iter().map(|e| {
                    (
                        format!("→ {}", graph.nodes[e.target].label),
                        e.flows,
                        e.blocked(),
                    )
                }))
                .collect();
            peers.sort_by_key(|p| std::cmp::Reverse(p.1));
            let kind = match node.kind {
                NodeKind::Namespace => "Namespace",
                NodeKind::Workload => "Workload",
                NodeKind::Folded => "Workloads",
                _ => "Endpoint",
            };
            let zoom_in = (node.kind == NodeKind::Namespace).then(|| {
                let weak = weak.clone();
                let filter = node.filter.clone();
                Button::new("graph-workloads")
                    .small()
                    .icon(IconName::Waypoints)
                    .label("Workloads")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        let filter = filter.clone();
                        weak.update(cx, |this, cx| {
                            this.add_term(&filter, cx);
                            this.set_zoom(Zoom::Workloads, cx);
                        })
                        .ok();
                    })
            });
            let heading = v_flex()
                .gap(u(8.0))
                .child(
                    h_flex()
                        .gap(u(8.0))
                        .child(
                            Icon::new(match node.kind {
                                NodeKind::Namespace => IconName::Folder,
                                NodeKind::Workload => IconName::Box,
                                NodeKind::Folded => IconName::Layers,
                                NodeKind::World => IconName::Globe,
                                _ => IconName::Server,
                            })
                            .size(14.0)
                            .color(colors.accent),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_size(u(12.5))
                                .child(Selectable::new("heading", node.label.clone())),
                        ),
                )
                .child(h_flex().gap(u(6.0)).child(show).children(zoom_in))
                .into_any_element();
            let traffic = Section::new(
                "section-traffic",
                format!("Traffic · last {}", view.window.label()),
            )
            .child(rows)
            .into_any_element();
            let counts = |label: String, flows: u64, blocked: u64| {
                h_flex()
                    .gap(u(8.0))
                    .text_size(u(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .child(label),
                    )
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .text_size(u(11.5))
                            .text_color(colors.text_muted)
                            .child(compact(flows)),
                    )
                    .child(
                        div()
                            .w(u(48.0))
                            .flex()
                            .justify_end()
                            .text_color(if blocked > 0 {
                                colors.red
                            } else {
                                colors.text_faint
                            })
                            .child(if blocked > 0 {
                                compact(blocked)
                            } else {
                                "—".into()
                            }),
                    )
            };
            let members = graph.members.get(&node.id).filter(|m| !m.is_empty());
            let peer_list = Section::new("section-peers", "Peers")
                .child(
                    card(colors).px(u(11.0)).py(u(9.0)).gap(u(3.0)).children(
                        peers
                            .into_iter()
                            .take(12)
                            .map(|(label, flows, blocked)| counts(label, flows, blocked)),
                    ),
                )
                .into_any_element();
            let mut sections = vec![traffic, peer_list];
            if let Some(members) = members {
                sections.push(
                    Section::new("section-workloads", "Workloads")
                        .child(
                            card(colors).px(u(11.0)).py(u(9.0)).gap(u(3.0)).children(
                                members
                                    .iter()
                                    .take(12)
                                    .map(|m| counts(m.label.clone(), m.flows, m.blocked)),
                            ),
                        )
                        .into_any_element(),
                );
            }
            (kind, heading, sections)
        }
        Selection::Edge(a, b) => {
            let (ia, ib) = (view.topology.index_of(a)?, view.topology.index_of(b)?);
            let edge = graph
                .edges
                .iter()
                .find(|e| e.source == ia && e.target == ib)?;
            let mut rows = KvList::new().label_width(84.0).row(
                "Volume",
                div()
                    .child(format!(
                        "{} · last {}",
                        volume(edge.flows, edge.bytes),
                        view.window.label()
                    ))
                    .into_any_element(),
            );
            if !graph.bytes_only {
                rows = rows.row(
                    "Verdicts",
                    h_flex()
                        .gap(u(8.0))
                        .when(edge.forwarded > 0, |this| {
                            this.child(
                                div()
                                    .text_color(colors.green)
                                    .child(format!("{} forwarded", compact(edge.forwarded))),
                            )
                        })
                        .when(edge.dropped > 0, |this| {
                            this.child(
                                div()
                                    .text_color(colors.red)
                                    .child(format!("{} dropped", compact(edge.dropped))),
                            )
                        })
                        .when(edge.no_reply > 0, |this| {
                            this.child(
                                div()
                                    .text_color(colors.yellow)
                                    .child(format!("{} no reply", compact(edge.no_reply))),
                            )
                        })
                        .into_any_element(),
                );
            }
            if !edge.ports.is_empty() {
                rows = rows.row(
                    "Ports",
                    kv_mono(
                        "value",
                        edge.ports
                            .iter()
                            .map(|(p, _)| p.to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                    .into_any_element(),
                );
            }
            let heading = v_flex()
                .gap(u(8.0))
                .child(
                    h_flex()
                        .gap(u(8.0))
                        .child(Icon::new(IconName::ArrowRight).size(14.0).color(
                            if edge.blocked() > 0 {
                                colors.red
                            } else {
                                colors.accent
                            },
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(fonts::MONO)
                                .text_size(u(12.5))
                                .child(Selectable::new(
                                    "heading",
                                    format!(
                                        "{} → {}",
                                        graph.nodes[ia].label, graph.nodes[ib].label
                                    ),
                                )),
                        ),
                )
                .child(
                    h_flex().gap(u(6.0)).child(show).children(
                        edge.policies
                            .iter()
                            .find_map(|p| p.policy.as_ref())
                            .and_then(|policy| {
                                Some((
                                    policy.name.clone(),
                                    widgets::policy_target(&view.cluster, policy, cx)?,
                                ))
                            })
                            .map(|(name, target)| {
                                Button::new("graph-open-policy")
                                    .small()
                                    .icon(IconName::Shield)
                                    .label(format!("Open {name}"))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        window.dispatch_action(
                                            Box::new(OpenView(ViewRequest::for_resource(
                                                ViewKind::Details,
                                                target.clone(),
                                            ))),
                                            cx,
                                        );
                                    })
                            }),
                    ),
                )
                .into_any_element();
            // `.stats`: volume, blocked, share.
            let tile = |value: String, label: &'static str, alarm: bool| {
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .px(u(10.0))
                    .py(u(9.0))
                    .rounded(u(kubyl_ui::sizes::RADIUS_CARD))
                    .bg(colors.surface)
                    .border_1()
                    .border_color(colors.border_variant)
                    .child(
                        div()
                            .truncate()
                            .text_size(u(17.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if alarm { colors.red } else { colors.text })
                            .child(value),
                    )
                    .child(
                        div()
                            .text_size(u(11.0))
                            .text_color(colors.text_faint)
                            .child(label),
                    )
            };
            let blocked = edge.blocked();
            let stats = h_flex()
                .gap(u(8.0))
                .child(if graph.bytes_only {
                    tile(widgets::bytes(edge.bytes), "bytes", false)
                } else {
                    tile(compact(edge.flows), "flows", false)
                })
                .child(tile(compact(blocked), "blocked", blocked > 0))
                .child(tile(
                    if edge.flows > 0 {
                        format!("{:.0} %", blocked as f64 * 100.0 / edge.flows as f64)
                    } else {
                        "—".into()
                    },
                    "blocked share",
                    blocked > 0,
                ))
                .into_any_element();
            let mut sections = vec![
                stats,
                Section::new("section-connection", "Connection")
                    .child(rows)
                    .into_any_element(),
            ];
            if !edge.policies.is_empty() {
                sections.push(
                    Section::new("section-blocked", "Blocked by policy")
                        .child(
                            v_flex()
                                .gap(u(6.0))
                                .px(u(12.0))
                                .py(u(11.0))
                                .rounded(u(kubyl_ui::sizes::RADIUS_CARD))
                                .bg(colors.red_soft)
                                .border_1()
                                .border_color(colors.red.opacity(0.22))
                                .children(edge.policies.iter().take(5).map(|policy| {
                                    h_flex()
                                        .items_start()
                                        .gap(u(8.0))
                                        .text_size(u(12.5))
                                        .child(
                                            Icon::new(IconName::Shield)
                                                .size(14.0)
                                                .color(colors.red),
                                        )
                                        .child(div().flex_1().min_w_0().child(policy.text.clone()))
                                        .child(
                                            div()
                                                .font_family(fonts::MONO)
                                                .text_size(u(11.5))
                                                .text_color(colors.text_dim)
                                                .child(compact(policy.flows)),
                                        )
                                })),
                        )
                        .into_any_element(),
                );
            }
            ("Connection", heading, sections)
        }
    };
    let close = kubyl_ui::IconButton::new("graph-panel-close", IconName::X)
        .icon_size(13.0)
        .on_click(move |_, _, cx| {
            weak.update(cx, |this, cx| this.select(None, cx)).ok();
        });
    Some(
        v_flex()
            .flex_none()
            .w(u(320.0))
            .h_full()
            .rounded(u(kubyl_ui::sizes::RADIUS_PANEL))
            .bg(colors.panel)
            .border_1()
            .border_color(colors.border_variant)
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_none()
                    .px(u(16.0))
                    .pt(u(12.0))
                    .gap(u(6.0))
                    .text_size(u(11.0))
                    .text_color(colors.text_faint)
                    .child(Icon::new(IconName::Waypoints).size(12.0))
                    .child(div().flex_1().child(title))
                    .child(close),
            )
            .child(kubyl_ui::SelectionScope::new(
                ("graph-panel", cx.entity_id().as_u64()),
                v_flex()
                    .id("graph-panel-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(u(12.0))
                    .child(
                        div()
                            .px(u(16.0))
                            .pt(u(6.0))
                            .pb(u(12.0))
                            .border_b_1()
                            .border_color(colors.border_variant)
                            .child(heading),
                    )
                    .child(
                        v_flex()
                            .px(u(12.0))
                            .pt(u(12.0))
                            .gap(u(14.0))
                            .children(sections),
                    ),
            ))
            .into_any_element(),
    )
}
