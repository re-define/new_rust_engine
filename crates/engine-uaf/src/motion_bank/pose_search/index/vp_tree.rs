//! Vantage-Point Tree (VP-Tree) mirroring UE6 `FVPTree` / `SearchVPTree`
//! with exact metric triangle-inequality pruning.

use super::{LEAF_SIZE, SmallStack};

enum VpNode {
    Leaf {
        first: usize,
        count: usize,
    },
    Internal {
        vantage: usize,
        inner_max: f64,
        outer_min: f64,
        inner: Option<usize>,
        outer: Option<usize>,
    },
}

pub(in crate::motion_bank::pose_search) struct VpTreeIndex {
    nodes: Vec<VpNode>,
    order: Vec<usize>,
}

impl VpTreeIndex {
    pub(super) fn build(samples: &[usize], matrix: &[f32], dims: usize) -> Self {
        let mut items = samples.to_vec();
        let mut nodes = Vec::new();
        let mut order = Vec::with_capacity(samples.len());
        build_vp_recursive(&mut items, matrix, dims, &mut nodes, &mut order);
        Self { nodes, order }
    }

    pub(super) fn search(
        &self,
        query: &[f32],
        matrix: &[f32],
        dims: usize,
        min_adjustment: f64,
        visit: &mut impl FnMut(usize) -> f64,
    ) {
        if self.nodes.is_empty() {
            return;
        }
        const EPS: f64 = 1e-4;
        let mut stack = SmallStack::new(0usize);

        while let Some(cur) = stack.pop() {
            match self.nodes[cur] {
                VpNode::Leaf { first, count } => {
                    for &sample in &self.order[first..first + count] {
                        let _ = visit(sample);
                    }
                }
                VpNode::Internal {
                    vantage,
                    inner_max,
                    outer_min,
                    inner,
                    outer,
                } => {
                    let best = visit(vantage);
                    let row = &matrix[vantage * dims..(vantage + 1) * dims];
                    let dist = euclid_dist(query, row);
                    let budget = (best - min_adjustment).max(0.0);
                    let radius = if budget.is_finite() {
                        budget.sqrt() + EPS
                    } else {
                        f64::INFINITY
                    };

                    let check_inner = inner.filter(|_| dist - radius <= inner_max);
                    let check_outer = outer.filter(|_| dist + radius >= outer_min);

                    // Visit the side containing `dist` first (push the farther side first).
                    let (far, near) = if dist <= inner_max {
                        (check_outer, check_inner)
                    } else {
                        (check_inner, check_outer)
                    };
                    if let Some(idx) = far {
                        stack.push(idx);
                    }
                    if let Some(idx) = near {
                        stack.push(idx);
                    }
                }
            }
        }
    }
}

fn build_vp_recursive(
    items: &mut [usize],
    matrix: &[f32],
    dims: usize,
    nodes: &mut Vec<VpNode>,
    order: &mut Vec<usize>,
) -> usize {
    let idx = nodes.len();
    if items.len() <= LEAF_SIZE {
        let first = order.len();
        order.extend_from_slice(items);
        nodes.push(VpNode::Leaf {
            first,
            count: items.len(),
        });
        return idx;
    }

    // Pick a deterministic vantage point from the midpoint to avoid worst-case
    // ordering on sorted clips.
    let vp_pos = items.len() / 2;
    items.swap(0, vp_pos);
    let vantage = items[0];
    let rest = &mut items[1..];
    let vp_row = &matrix[vantage * dims..(vantage + 1) * dims];

    let mut dists: Vec<(usize, f64)> = rest
        .iter()
        .map(|&s| {
            let row = &matrix[s * dims..(s + 1) * dims];
            (s, euclid_dist(vp_row, row))
        })
        .collect();
    let mid = dists.len() / 2;
    dists.select_nth_unstable_by(mid, |a, b| a.1.total_cmp(&b.1));

    let inner_max = dists[..mid].iter().map(|&(_, d)| d).fold(0.0f64, f64::max);
    let outer_min = dists[mid..]
        .iter()
        .map(|&(_, d)| d)
        .fold(f64::INFINITY, f64::min);

    let mut inner_items: Vec<usize> = dists[..mid].iter().map(|&(s, _)| s).collect();
    let mut outer_items: Vec<usize> = dists[mid..].iter().map(|&(s, _)| s).collect();

    nodes.push(VpNode::Internal {
        vantage,
        inner_max,
        outer_min,
        inner: None,
        outer: None,
    });
    let inner = (!inner_items.is_empty())
        .then(|| build_vp_recursive(&mut inner_items, matrix, dims, nodes, order));
    let outer = (!outer_items.is_empty())
        .then(|| build_vp_recursive(&mut outer_items, matrix, dims, nodes, order));
    if let VpNode::Internal {
        inner: ref mut i_slot,
        outer: ref mut o_slot,
        ..
    } = nodes[idx]
    {
        *i_slot = inner;
        *o_slot = outer;
    }
    idx
}

#[inline]
fn euclid_dist(a: &[f32], b: &[f32]) -> f64 {
    super::super::distance(a, b).sqrt()
}
