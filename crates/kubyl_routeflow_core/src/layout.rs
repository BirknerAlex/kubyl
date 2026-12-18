//! A layered layout, left to right: a column per rank, rows ordered to keep edges short. The
//! certificate lane (Secrets, Certificates, Issuers) sits under the main flow.

use std::collections::{BTreeMap, HashMap};

use crate::model::{Graph, NodeId};

pub const NODE_W: f32 = 210.0;
pub const NODE_H: f32 = 66.0;
pub const COL_GAP: f32 = 84.0;
pub const ROW_GAP: f32 = 22.0;
/// Space between the main flow and the certificate lane.
pub const LANE_GAP: f32 = 56.0;

/// Top-left corners of the nodes, in layout units.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub positions: BTreeMap<NodeId, [f32; 2]>,
    pub width: f32,
    pub height: f32,
    /// Where the certificate lane starts (its top), when there is one.
    pub lane_top: Option<f32>,
}

impl Layout {
    /// Where an edge starts (right middle of the source) and ends (left middle of the target).
    pub fn edge_ends(&self, from: &str, to: &str) -> Option<([f32; 2], [f32; 2])> {
        let a = self.positions.get(from)?;
        let b = self.positions.get(to)?;
        Some((
            [a[0] + NODE_W, a[1] + NODE_H / 2.0],
            [b[0], b[1] + NODE_H / 2.0],
        ))
    }
}

/// Lays the graph out.
pub fn layout(graph: &Graph) -> Layout {
    if graph.nodes.is_empty() {
        return Layout::default();
    }
    let ranks = ranks(graph);
    let main: Vec<&NodeId> = graph
        .nodes
        .values()
        .filter(|n| !n.kind.is_tls())
        .map(|n| &n.id)
        .collect();
    let lane: Vec<&NodeId> = graph
        .nodes
        .values()
        .filter(|n| n.kind.is_tls())
        .map(|n| &n.id)
        .collect();

    let main_cols = order(graph, &ranks, &main);
    let lane_cols = order(graph, &ranks, &lane);
    let max_rank = ranks.values().copied().max().unwrap_or(0);

    let column_height = |cols: &BTreeMap<usize, Vec<NodeId>>| {
        cols.values()
            .map(|c| c.len() as f32 * (NODE_H + ROW_GAP) - ROW_GAP)
            .fold(0.0_f32, f32::max)
    };
    let main_h = column_height(&main_cols);
    let lane_h = column_height(&lane_cols);

    let mut positions = BTreeMap::new();
    let place = |cols: &BTreeMap<usize, Vec<NodeId>>,
                 top: f32,
                 height: f32,
                 positions: &mut BTreeMap<NodeId, [f32; 2]>| {
        for (rank, ids) in cols {
            let h = ids.len() as f32 * (NODE_H + ROW_GAP) - ROW_GAP;
            let y0 = top + (height - h) / 2.0;
            for (row, id) in ids.iter().enumerate() {
                positions.insert(
                    id.clone(),
                    [
                        *rank as f32 * (NODE_W + COL_GAP),
                        y0 + row as f32 * (NODE_H + ROW_GAP),
                    ],
                );
            }
        }
    };
    place(&main_cols, 0.0, main_h, &mut positions);
    let lane_top = (!lane_cols.is_empty()).then_some(if main_cols.is_empty() {
        0.0
    } else {
        main_h + LANE_GAP
    });
    if let Some(top) = lane_top {
        place(&lane_cols, top, lane_h, &mut positions);
    }
    Layout {
        positions,
        width: (max_rank + 1) as f32 * (NODE_W + COL_GAP) - COL_GAP,
        height: lane_top.map(|t| t + lane_h).unwrap_or(main_h),
        lane_top,
    }
}

/// Longest path from a source: a node sits right of everything that feeds it.
fn ranks(graph: &Graph) -> HashMap<NodeId, usize> {
    let mut ranks: HashMap<NodeId, usize> = graph.nodes.keys().map(|k| (k.clone(), 0)).collect();
    // A DAG settles in `nodes` rounds; a cycle (shouldn't happen) stops there too.
    for _ in 0..graph.nodes.len() {
        let mut changed = false;
        for edge in &graph.edges {
            let (Some(&a), Some(&b)) = (ranks.get(&edge.from), ranks.get(&edge.to)) else {
                continue;
            };
            if b < a + 1 && a < graph.nodes.len() {
                ranks.insert(edge.to.clone(), a + 1);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    ranks
}

/// Rows per rank, ordered by the mean position of their neighbours (a few sweeps).
fn order(
    graph: &Graph,
    ranks: &HashMap<NodeId, usize>,
    ids: &[&NodeId],
) -> BTreeMap<usize, Vec<NodeId>> {
    let mut cols: BTreeMap<usize, Vec<NodeId>> = BTreeMap::new();
    for id in ids {
        cols.entry(ranks[*id]).or_default().push((*id).clone());
    }
    for sweep in 0..4 {
        let forward = sweep % 2 == 0;
        let keys: Vec<usize> = if forward {
            cols.keys().copied().collect()
        } else {
            cols.keys().rev().copied().collect()
        };
        for rank in keys {
            // The position of every node in the other columns, as of now.
            let index: HashMap<&str, usize> = cols
                .values()
                .flat_map(|c| c.iter().enumerate().map(|(i, id)| (id.as_str(), i)))
                .collect();
            let Some(col) = cols.get(&rank) else { continue };
            let mut keyed: Vec<(f32, NodeId)> = col
                .iter()
                .enumerate()
                .map(|(own, id)| {
                    let neighbours: Vec<f32> = graph
                        .edges
                        .iter()
                        .filter_map(|e| {
                            let other = if &e.to == id && forward {
                                Some(&e.from)
                            } else if &e.from == id && !forward {
                                Some(&e.to)
                            } else {
                                None
                            }?;
                            index.get(other.as_str()).map(|i| *i as f32)
                        })
                        .collect();
                    let mean = if neighbours.is_empty() {
                        own as f32
                    } else {
                        neighbours.iter().sum::<f32>() / neighbours.len() as f32
                    };
                    (mean, id.clone())
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            cols.insert(rank, keyed.into_iter().map(|(_, id)| id).collect());
        }
    }
    cols
}
