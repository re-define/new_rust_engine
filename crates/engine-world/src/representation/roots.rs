//! Root tiles may be kilometres apart or belong to different mesh families.
//! A flat, immutable split order avoids walking the full catalog per view.
use super::{RepresentationNode, Visitor};
use glam::{DVec2, DVec3};
use std::ops::Range;

const LEAF_ROOTS: usize = 16;

pub(super) struct Roots {
    ids: Vec<u32>,
    groups: Vec<Group>,
}
struct Group {
    min: DVec2,
    max: DVec2,
    // Left child follows the parent. Leaves use a range into ids.
    right: usize,
    range: Range<usize>,
    active: bool,
}

impl Roots {
    pub fn new(ids: Vec<u32>, nodes: &[RepresentationNode]) -> Self {
        let mut tree = Self {
            ids,
            groups: Vec::new(),
        };
        if tree.ids.len() > LEAF_ROOTS {
            tree.build(nodes, 0..tree.ids.len());
        }
        tree
    }
    fn build(&mut self, nodes: &[RepresentationNode], range: Range<usize>) -> usize {
        let ids = &mut self.ids[range.clone()];
        let (mut lo, mut hi) = (DVec3::INFINITY, DVec3::NEG_INFINITY);
        for &id in ids.iter() {
            let n = &nodes[id as usize];
            lo = lo.min(n.min);
            hi = hi.max(n.max);
        }
        let index = self.groups.len();
        self.groups.push(Group {
            min: DVec2::new(lo.x, lo.z),
            max: DVec2::new(hi.x, hi.z),
            range: range.clone(),
            right: 0,
            active: false,
        });
        if ids.len() > LEAF_ROOTS {
            let extent = hi - lo;
            let axis = if extent.x >= extent.z { 0 } else { 2 };
            let center = |id: u32| {
                let n = &nodes[id as usize];
                0.5 * n.min[axis] + 0.5 * n.max[axis]
            };
            let half = ids.len() / 2;
            ids.select_nth_unstable_by(half, |&a, &b| {
                center(a).total_cmp(&center(b)).then(a.cmp(&b))
            });
            let mid = range.start + half;
            self.build(nodes, range.start..mid);
            self.groups[index].right = self.build(nodes, mid..range.end);
        } else {
            ids.sort_unstable();
        }
        index
    }
    pub fn visit<F: Fn(glam::DVec3, glam::DVec3) -> bool>(&mut self, visitor: &mut Visitor<'_, F>) {
        if self.groups.is_empty() {
            for &id in &self.ids {
                visitor.visit(id);
            }
        } else {
            let bounds = visitor.plan.render_bounds(visitor.config.prewarm_m);
            self.query(0, bounds, visitor);
        }
    }
    fn query<F: Fn(glam::DVec3, glam::DVec3) -> bool>(
        &mut self,
        index: usize,
        bounds: (DVec2, DVec2),
        visitor: &mut Visitor<'_, F>,
    ) -> bool {
        let g = &self.groups[index];
        // Keep descending into outgoing subtrees while their individual
        // retention timers are running. A synchronous cut drops that history.
        if (!g.active || visitor.dt.is_none())
            && (g.max.cmplt(bounds.0).any() || g.min.cmpgt(bounds.1).any())
        {
            self.groups[index].active = false;
            return false;
        }
        let active = if g.right == 0 {
            let mut live = false;
            for &id in &self.ids[g.range.clone()] {
                visitor.visit(id);
                live |= visitor.history[id as usize].active;
            }
            live
        } else {
            let right = g.right;
            let left_active = self.query(index + 1, bounds, visitor);
            let right_active = self.query(right, bounds, visitor);
            left_active || right_active
        };
        self.groups[index].active = active;
        active
    }
}
