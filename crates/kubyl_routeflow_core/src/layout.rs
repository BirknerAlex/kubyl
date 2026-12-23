//! A tidy tree: every node sits in the column (or row) of its rank, and a parent is centred over
//! the children it brought in, so each route reads as one strand instead of a matrix. A node
//! several parents point at (a shared Service, a Gateway) is placed once, under the first.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::model::{Graph, NodeId};

pub const NODE_W: f32 = 210.0;
pub const NODE_H: f32 = 66.0;
/// Space between two ranks, along the flow. Wider going down: the edge labels sit there.
const RANK_GAP_DOWN: f32 = 56.0;
const RANK_GAP_RIGHT: f32 = 84.0;
/// Space between two nodes of a rank, across the flow.
const SIDE_GAP_DOWN: f32 = 24.0;
const SIDE_GAP_RIGHT: f32 = 22.0;

/// Which way the flow runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Client on top, Pods at the bottom.
    #[default]
    Down,
    /// Client on the left, Pods on the right.
    Right,
}

/// What to lay out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutOptions {
    pub direction: Direction,
    /// Whether the certificate nodes (Secret, Certificate, Issuer, Challenge) are part of it.
    pub certificates: bool,
    /// Whether the policy nodes under the Pods are part of it.
    pub policies: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            direction: Direction::Down,
            certificates: false,
            policies: false,
        }
    }
}

/// Top-left corners of the nodes, in layout units. Nodes that are not laid out have none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub positions: BTreeMap<NodeId, [f32; 2]>,
    pub width: f32,
    pub height: f32,
    pub direction: Direction,
}

impl Layout {
    /// Where an edge starts (below or right of the source) and ends (above or left of the
    /// target).
    pub fn edge_ends(&self, from: &str, to: &str) -> Option<([f32; 2], [f32; 2])> {
        let a = self.positions.get(from)?;
        let b = self.positions.get(to)?;
        Some(match self.direction {
            Direction::Down => (
                [a[0] + NODE_W / 2.0, a[1] + NODE_H],
                [b[0] + NODE_W / 2.0, b[1]],
            ),
            Direction::Right => (
                [a[0] + NODE_W, a[1] + NODE_H / 2.0],
                [b[0], b[1] + NODE_H / 2.0],
            ),
        })
    }
}

/// Lays the graph out, flowing down, without the certificates.
pub fn layout(graph: &Graph) -> Layout {
    layout_with(graph, &LayoutOptions::default())
}

/// Lays the graph out.
pub fn layout_with(graph: &Graph, options: &LayoutOptions) -> Layout {
    let ids: Vec<&NodeId> = graph
        .nodes
        .values()
        .filter(|n| {
            (options.certificates || !n.kind.is_tls()) && (options.policies || !n.kind.is_policy())
        })
        .map(|n| &n.id)
        .collect();
    if ids.is_empty() {
        return Layout {
            direction: options.direction,
            ..Layout::default()
        };
    }
    let present: HashSet<&str> = ids.iter().map(|s| s.as_str()).collect();
    // Children in the order the edges were added (the order of the rules), per node.
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut has_parent: HashSet<&str> = HashSet::new();
    for e in &graph.edges {
        if present.contains(e.from.as_str()) && present.contains(e.to.as_str()) {
            let list = children.entry(e.from.as_str()).or_default();
            if !list.contains(&e.to.as_str()) {
                list.push(e.to.as_str());
            }
            has_parent.insert(e.to.as_str());
        }
    }
    let ranks = ranks(&ids, &children);

    // Across the flow, in node widths (or heights): leaves take the next free slot, a parent
    // the middle of the children it placed.
    let mut cross: HashMap<&str, f32> = HashMap::new();
    let mut cursor = 0.0_f32;
    let mut roots: Vec<&str> = ids
        .iter()
        .map(|s| s.as_str())
        .filter(|id| !has_parent.contains(id))
        .collect();
    // A cycle has no root: start anywhere.
    if roots.is_empty() {
        roots.push(ids[0].as_str());
    }
    for root in order_roots(roots, &children) {
        place(root, &children, &mut cross, &mut cursor);
    }
    for id in &ids {
        if !cross.contains_key(id.as_str()) {
            place(id.as_str(), &children, &mut cross, &mut cursor);
        }
    }

    // Keep the nodes of one rank apart where a parent's middle pulled them together.
    let mut by_rank: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
    for id in &ids {
        by_rank.entry(ranks[id.as_str()]).or_default().push(id);
    }
    for list in by_rank.values_mut() {
        list.sort_by(|a, b| cross[a].total_cmp(&cross[b]).then_with(|| a.cmp(b)));
        let mut next = f32::MIN;
        for id in list.iter() {
            let c = cross[id].max(next);
            cross.insert(id, c);
            next = c + 1.0;
        }
    }
    // A node several parents point at belongs in the middle of them, not under the first: a few
    // sweeps of averaging (and ordering) over the neighbours on one side, then the other.
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    for (from, kids) in &children {
        for kid in kids {
            parents.entry(kid).or_default().push(from);
        }
    }
    refine(&mut cross, by_rank, &parents, &children);
    let low = cross.values().copied().fold(f32::MAX, f32::min);

    let (rank_extent, side_extent, rank_gap, side_gap) = match options.direction {
        Direction::Down => (NODE_H, NODE_W, RANK_GAP_DOWN, SIDE_GAP_DOWN),
        Direction::Right => (NODE_W, NODE_H, RANK_GAP_RIGHT, SIDE_GAP_RIGHT),
    };
    let max_rank = ranks.values().copied().max().unwrap_or(0);
    let max_cross = cross.values().copied().fold(0.0_f32, f32::max) - low;
    let along = |rank: usize| rank as f32 * (rank_extent + rank_gap);
    let across = |c: f32| (c - low) * (side_extent + side_gap);
    let mut positions = BTreeMap::new();
    for id in &ids {
        let (r, c) = (along(ranks[id.as_str()]), across(cross[id.as_str()]));
        positions.insert(
            (*id).clone(),
            match options.direction {
                Direction::Down => [c, r],
                Direction::Right => [r, c],
            },
        );
    }
    let rank_total = (max_rank + 1) as f32 * (rank_extent + rank_gap) - rank_gap;
    let side_total = max_cross * (side_extent + side_gap) + side_extent;
    let (width, height) = match options.direction {
        Direction::Down => (side_total, rank_total),
        Direction::Right => (rank_total, side_total),
    };
    Layout {
        positions,
        width,
        height,
        direction: options.direction,
    }
}

/// Moves every node toward the middle of its neighbours (parents going down, children going
/// up), reorders each rank by that, and keeps the nodes of a rank at least one slot apart.
fn refine<'a>(
    cross: &mut HashMap<&'a str, f32>,
    mut order: BTreeMap<usize, Vec<&'a str>>,
    parents: &HashMap<&'a str, Vec<&'a str>>,
    children: &HashMap<&'a str, Vec<&'a str>>,
) {
    for sweep in 0..12 {
        let down = sweep % 2 == 0;
        let ranks: Vec<usize> = if down {
            order.keys().copied().collect()
        } else {
            order.keys().rev().copied().collect()
        };
        for rank in ranks {
            let Some(list) = order.get_mut(&rank) else {
                continue;
            };
            let desired: Vec<f32> = list
                .iter()
                .map(|id| {
                    let neighbours = if down {
                        parents.get(id)
                    } else {
                        children.get(id)
                    };
                    let xs: Vec<f32> = neighbours
                        .into_iter()
                        .flatten()
                        .filter_map(|n| cross.get(n).copied())
                        .collect();
                    if xs.is_empty() {
                        cross[id]
                    } else {
                        xs.iter().sum::<f32>() / xs.len() as f32
                    }
                })
                .collect();
            let mut idx: Vec<usize> = (0..list.len()).collect();
            idx.sort_by(|&a, &b| desired[a].total_cmp(&desired[b]).then(a.cmp(&b)));
            let sorted: Vec<&str> = idx.iter().map(|&i| list[i]).collect();
            let want: Vec<f32> = idx.iter().map(|&i| desired[i]).collect();
            let mut pos = want.clone();
            for i in 1..pos.len() {
                if pos[i] < pos[i - 1] + 1.0 {
                    pos[i] = pos[i - 1] + 1.0;
                }
            }
            // Spreading to the right shifted the rank; put the middle back.
            let shift = want.iter().zip(&pos).map(|(w, p)| w - p).sum::<f32>() / pos.len() as f32;
            for (id, p) in sorted.iter().zip(&pos) {
                cross.insert(id, p + shift);
            }
            *list = sorted;
        }
    }
}

/// The order the roots are laid out in: after the one with the most below it, always the one
/// that shares the most with what is placed already, so Ingresses that point at the same
/// Services sit next to each other and their edges stay short.
fn order_roots<'a>(roots: Vec<&'a str>, children: &HashMap<&'a str, Vec<&'a str>>) -> Vec<&'a str> {
    let below = |root: &'a str| -> HashSet<&'a str> {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if seen.insert(id) {
                stack.extend(children.get(id).into_iter().flatten().copied());
            }
        }
        seen
    };
    let mut left: Vec<(&str, HashSet<&str>)> = roots.into_iter().map(|r| (r, below(r))).collect();
    left.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
    let mut ordered = Vec::new();
    let mut placed: HashSet<&str> = HashSet::new();
    while !left.is_empty() {
        let best = (0..left.len())
            .max_by(|&a, &b| {
                let shared = |i: usize| left[i].1.intersection(&placed).count();
                shared(a)
                    .cmp(&shared(b))
                    // Roots with more below go first; then by name.
                    .then_with(|| left[a].1.len().cmp(&left[b].1.len()))
                    .then_with(|| left[b].0.cmp(left[a].0))
            })
            .unwrap_or(0);
        let (root, reach) = left.remove(best);
        placed.extend(reach);
        ordered.push(root);
    }
    ordered
}

/// Places `id` and, first, the children nobody placed yet.
fn place<'a>(
    id: &'a str,
    children: &HashMap<&'a str, Vec<&'a str>>,
    cross: &mut HashMap<&'a str, f32>,
    cursor: &mut f32,
) {
    // Iterative post-order: a Pods → … chain is short, but a large graph shouldn't be able to
    // overflow the stack.
    let mut stack: Vec<(&str, bool)> = vec![(id, false)];
    let mut open: HashSet<&str> = HashSet::new();
    while let Some((node, done)) = stack.pop() {
        if done {
            let placed_here: Vec<f32> = children
                .get(node)
                .into_iter()
                .flatten()
                .filter(|k| open.contains(*k))
                .filter_map(|k| cross.get(k).copied())
                .collect();
            let c = if placed_here.is_empty() {
                let c = *cursor;
                *cursor += 1.0;
                c
            } else {
                let lo = placed_here.iter().copied().fold(f32::MAX, f32::min);
                let hi = placed_here.iter().copied().fold(f32::MIN, f32::max);
                (lo + hi) / 2.0
            };
            cross.insert(node, c);
            continue;
        }
        if cross.contains_key(node) || !open.insert(node) {
            continue;
        }
        stack.push((node, true));
        for kid in children
            .get(node)
            .into_iter()
            .flatten()
            .rev()
            .filter(|k| !cross.contains_key(*k) && !open.contains(*k))
        {
            stack.push((kid, false));
        }
    }
}

/// Longest path from a source: a node sits after everything that feeds it.
fn ranks<'a>(
    ids: &[&'a NodeId],
    children: &HashMap<&'a str, Vec<&'a str>>,
) -> HashMap<&'a str, usize> {
    let mut ranks: HashMap<&str, usize> = ids.iter().map(|k| (k.as_str(), 0)).collect();
    // A DAG settles in `nodes` rounds; a cycle (shouldn't happen) stops there too.
    for _ in 0..ids.len() {
        let mut changed = false;
        for (from, kids) in children {
            let a = ranks[from];
            for kid in kids {
                if ranks[kid] < a + 1 && a < ids.len() {
                    ranks.insert(kid, a + 1);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    ranks
}
