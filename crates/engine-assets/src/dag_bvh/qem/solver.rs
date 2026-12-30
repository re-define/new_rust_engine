//! Priority-queue edge-collapse solver for Garland-Heckbert QEM simplification.

use super::fit::Fit;
use super::ring::EdgeRing;
use super::{Metric, NORMAL_SEAM_SQ, Reduction, Vertex};
use glam::Vec3;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

#[derive(Clone, Copy)]
struct CollapseCandidate {
    cost: f64,
    u: usize,
    v: usize,
    keep_v: bool,
    can_move: bool,
}

impl PartialEq for CollapseCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.u == other.u && self.v == other.v
    }
}
impl Eq for CollapseCandidate {}
impl PartialOrd for CollapseCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for CollapseCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| self.u.cmp(&other.u))
            .then_with(|| self.v.cmp(&other.v))
    }
}

struct Solver<'a> {
    metric: Metric<'a>,
    priority: f32,
    movable: bool,
    max_displacement: Option<f32>,
    l2g: Vec<u32>,
    local_tris: Vec<[usize; 3]>,
    vertices: Vec<Vertex>,
    samples: Option<Vec<crate::appearance::Sample>>,
    locked: Vec<bool>,
    flat: Vec<bool>,
    fits: Vec<Fit>,
    normals: Vec<Vec3>,
    adj_tris: Vec<Vec<usize>>,
    displacement: Option<Vec<f32>>,
    remap: Vec<usize>,
    tri_alive: Vec<bool>,
    alive_count: usize,
    moved: Vec<bool>,
    max_err_sq: f64,
}

fn index_local_triangles(group_tris: &[[u32; 3]]) -> (Vec<u32>, Vec<[usize; 3]>) {
    let mut g2l: HashMap<u32, usize> = HashMap::with_capacity(group_tris.len());
    let mut l2g: Vec<u32> = Vec::with_capacity(group_tris.len());
    let mut local_tris: Vec<[usize; 3]> = Vec::with_capacity(group_tris.len());
    for &t in group_tris {
        let mut lt = [0usize; 3];
        for k in 0..3 {
            let g = t[k];
            let l = *g2l.entry(g).or_insert_with(|| {
                let idx = l2g.len();
                l2g.push(g);
                idx
            });
            lt[k] = l;
        }
        if lt[0] != lt[1] && lt[1] != lt[2] && lt[2] != lt[0] {
            local_tris.push(lt);
        }
    }
    (l2g, local_tris)
}

impl<'a> Solver<'a> {
    fn build(
        metric: Metric<'a>,
        group_tris: &[[u32; 3]],
        locked_global_verts: &HashSet<u32>,
        max_displacement: Option<f32>,
        movable: bool,
    ) -> (Self, BinaryHeap<CollapseCandidate>) {
        let (l2g, local_tris) = index_local_triangles(group_tris);

        let priority = metric.surface.map_or(0., crate::BakeSurface::sensitivity);
        let vertices: Vec<Vertex> = l2g.iter().map(|&g| metric.vertex(g as usize)).collect();
        // Only the static HLOD template pass samples a material. Its endpoint
        // indices are stable. CLOD never allocates or consults this table.
        let samples = metric.surface.map(|surface| {
            debug_assert!(!movable);
            vertices.iter().map(|v| surface.sample(v.uv)).collect()
        });
        let nv = l2g.len();
        let mut locked = vec![false; nv];
        let mut flat = vec![false; nv];
        let mut edge_use: HashMap<(usize, usize), u32> =
            HashMap::with_capacity(local_tris.len() * 2);
        let mut fits = vec![Fit::default(); nv];
        let mut normals = Vec::with_capacity(local_tris.len());
        let mut adj_tris: Vec<Vec<usize>> = vec![Vec::new(); nv];

        for (ti, &t) in local_tris.iter().enumerate() {
            let p0 = vertices[t[0]].pos;
            let p1 = vertices[t[1]].pos;
            let p2 = vertices[t[2]].pos;
            let n = (p1 - p0).cross(p2 - p0);
            normals.push(n.normalize_or_zero());
            let area2 = n.length();
            if area2 > 1e-8 {
                // A short bevel edge can control a very large triangle. Its
                // squared length is a poor bound on the change in specular light.
                // Mark constant *authored* normals separately from smooth curves.
                let [a, b, c] = t.map(|i| vertices[i].n);
                let planar =
                    a.length_squared() > 0.5 && a.abs_diff_eq(b, 1e-5) && a.abs_diff_eq(c, 1e-5);
                let q = Fit::face(t.map(|i| vertices[i]), movable);
                for &i in &t {
                    flat[i] |= planar;
                    fits[i].add(&q);
                }
            } else {
                // A degenerate neighbour must not turn into visible geometry.
                for &i in &t {
                    locked[i] = true;
                }
            }
            for i in t {
                adj_tris[i].push(ti);
            }
            for k in 0..3 {
                let a = t[k];
                let b = t[(k + 1) % 3];
                let key = if a < b { (a, b) } else { (b, a) };
                *edge_use.entry(key).or_default() += 1;
            }
        }

        for (l, &g) in l2g.iter().enumerate() {
            if locked_global_verts.contains(&g) {
                locked[l] = true;
            }
        }

        // Open edges include attribute seams whose geometric neighbours have
        // different indices. A plane quadric cannot measure motion inside the
        // plane, so a finite cost multiplier cannot protect these boundaries.
        // Conservatively pin non-manifold edges as well.
        for (&(a, b), &uses) in &edge_use {
            if uses != 2 {
                locked[a] = true;
                locked[b] = true;
            }
        }

        let alive_count = local_tris.len();
        let solver = Self {
            metric,
            priority,
            movable,
            max_displacement,
            l2g,
            local_tris,
            vertices,
            samples,
            locked,
            flat,
            fits,
            normals,
            adj_tris,
            displacement: max_displacement.map(|_| vec![0_f32; nv]),
            remap: (0..nv).collect(),
            tri_alive: vec![true; alive_count],
            alive_count,
            moved: vec![false; nv],
            max_err_sq: 0.0,
        };

        let mut heap = BinaryHeap::with_capacity(edge_use.len());
        for (&(a, b), &uses) in &edge_use {
            if uses == 2
                && let Some(edge) = solver.candidate(a, b)
            {
                heap.push(edge);
            }
        }
        (solver, heap)
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.remap[x] != x {
            self.remap[x] = self.remap[self.remap[x]];
            x = self.remap[x];
        }
        x
    }

    fn candidate(&self, a: usize, b: usize) -> Option<CollapseCandidate> {
        let va = self.vertices[a];
        let vb = self.vertices[b];
        let angle = va.n.distance_squared(vb.n);
        let pin_a = self.locked[a] || self.flat[a] && (!self.flat[b] || angle > NORMAL_SEAM_SQ);
        let pin_b = self.locked[b] || self.flat[b] && (!self.flat[a] || angle > NORMAL_SEAM_SQ);
        if pin_a && pin_b {
            return None;
        }
        let mut sum = self.fits[a];
        sum.add(&self.fits[b]);
        let q = if self.movable {
            sum.metric()
        } else {
            sum.geometry
        };
        let ca = q.eval(va.pos);
        let cb = q.eval(vb.pos);
        let keep_v = pin_b || (!pin_a && cb < ca);
        let can_move = self.movable && !pin_a && !pin_b;
        let mut cost = if keep_v { cb } else { ca };
        if can_move {
            cost = cost.min(q.eval((va.pos + vb.pos) * 0.5));
        }
        let texel = (va.uv - vb.uv).length_squared().min(1.);
        let contrast = self.samples.as_ref().map_or(0., |s| s[a].difference(&s[b]));
        let change =
            (0.04 + self.priority * 0.14) * angle + 0.015 * texel + 0.15 * contrast * contrast;
        Some(CollapseCandidate {
            cost: cost.max(0.)
                + f64::from(va.pos.distance_squared(vb.pos)) * (0.0025 + f64::from(change)),
            u: a,
            v: b,
            keep_v,
            can_move,
        })
    }

    /// New vertices in a common skin chart can copy the palette exactly.
    /// Across a joint transition use an original endpoint instead.
    fn same_skin(&self, dst: usize, src: usize) -> bool {
        let i = self.l2g[dst] as usize;
        let j = self.l2g[src] as usize;
        self.metric.mesh.joints.get(i) == self.metric.mesh.joints.get(j)
            && self.metric.mesh.weights.get(i) == self.metric.mesh.weights.get(j)
    }

    fn try_collapse(
        &mut self,
        cand: CollapseCandidate,
        ring: &mut EdgeRing,
        heap: &mut BinaryHeap<CollapseCandidate>,
    ) {
        let ru = self.find(cand.u);
        let rv = self.find(cand.v);
        if ru == rv {
            return;
        }
        let Some(current) = self.candidate(ru, rv) else {
            return;
        };
        if current.cost > cand.cost {
            heap.push(current);
            return;
        }
        let (dst, src) = if current.keep_v { (rv, ru) } else { (ru, rv) };
        let a = self.vertices[dst];
        let b = self.vertices[src];
        if let (Some(radii), Some(limit)) = (&self.displacement, self.max_displacement)
            && radii[src] + b.pos.distance(a.pos) > limit
        {
            return;
        }
        if !ring.gather(
            [dst, src],
            &self.adj_tris,
            &self.tri_alive,
            &self.local_tris,
            &self.vertices,
        ) {
            return;
        }
        let mut merged = self.fits[dst];
        merged.add(&self.fits[src]);
        let normal_limit = 0.5 + self.priority * 0.3;
        let mut chosen = None;
        if current.can_move && self.same_skin(dst, src) {
            let volume = ring.volume(&self.local_tris, &self.vertices, a.pos, b.pos);
            let mid = (a.pos + b.pos) * 0.5;
            let edge_sq = a.pos.distance_squared(b.pos);
            for p in merged.metric().proposals(a.pos, b.pos, volume) {
                if p.distance_squared(mid) > edge_sq || !p.is_finite() {
                    continue;
                }
                let v = merged.reconstruct(p, a, b);
                if ring.accepts(
                    &self.local_tris,
                    &self.vertices,
                    &self.normals,
                    v,
                    normal_limit,
                ) {
                    chosen = Some(v);
                    break;
                }
            }
        }
        if let Some(v) = chosen {
            self.vertices[dst] = v;
            self.moved[dst] = true;
        } else if !ring.accepts(
            &self.local_tris,
            &self.vertices,
            &self.normals,
            a,
            normal_limit,
        ) {
            return;
        }
        let p = self.vertices[dst].pos;
        self.max_err_sq = self.max_err_sq.max(merged.geometry.eval(p));
        if let Some(radii) = &mut self.displacement {
            radii[dst] = radii[dst].max(radii[src] + b.pos.distance(p));
        }
        self.remap[src] = dst;
        self.fits[dst] = merged;
        for ti in std::mem::take(&mut self.adj_tris[src]) {
            if !self.tri_alive[ti] {
                continue;
            }
            let t = &mut self.local_tris[ti];
            if t.contains(&dst) {
                self.tri_alive[ti] = false;
                self.alive_count -= 1;
            } else {
                for v in t.iter_mut() {
                    if *v == src {
                        *v = dst;
                    }
                }
                self.adj_tris[dst].push(ti);
            }
        }
    }

    fn run(&mut self, heap: &mut BinaryHeap<CollapseCandidate>, target_tris: usize) {
        let mut ring = EdgeRing::new();
        while self.alive_count > target_tris {
            let Some(cand) = heap.pop() else {
                break;
            };
            self.try_collapse(cand, &mut ring, heap);
        }
    }

    fn finish(mut self, fallback: &[[u32; 3]]) -> Reduction {
        let nv = self.l2g.len();
        let mut generated = Vec::new();
        for i in 0..nv {
            if self.moved[i] && self.remap[i] == i {
                let idx = self.metric.mesh.positions.len() + generated.len();
                generated.push((self.vertices[i], self.l2g[i]));
                self.l2g[i] = u32::try_from(idx).expect("DAG vertex index exceeds u32");
            }
        }
        let mut out = Vec::with_capacity(self.alive_count);
        for ti in 0..self.tri_alive.len() {
            if !self.tri_alive[ti] {
                continue;
            }
            let t = self.local_tris[ti];
            let a = self.find(t[0]);
            let b = self.find(t[1]);
            let c = self.find(t[2]);
            if a != b && b != c && c != a {
                out.push([self.l2g[a], self.l2g[b], self.l2g[c]]);
            }
        }
        if out.is_empty() {
            return Reduction {
                triangles: fallback.to_vec(),
                error: 0.,
                generated: Vec::new(),
            };
        }
        let error = self.displacement.map_or_else(
            || self.max_err_sq.sqrt() as f32,
            |r| r.into_iter().fold(0_f32, f32::max),
        );
        Reduction {
            triangles: out,
            error,
            generated,
        }
    }
}

pub(super) fn solve(
    metric: Metric<'_>,
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
    max_displacement: Option<f32>,
    movable: bool,
) -> Reduction {
    if group_tris.len() <= target_tris || group_tris.len() <= 4 {
        return Reduction {
            triangles: group_tris.to_vec(),
            error: 0.,
            generated: Vec::new(),
        };
    }
    let (mut solver, mut heap) = Solver::build(
        metric,
        group_tris,
        locked_global_verts,
        max_displacement,
        movable,
    );
    solver.run(&mut heap, target_tris);
    solver.finish(group_tris)
}
