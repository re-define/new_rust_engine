//! Garland-Heckbert simplification shared by rigid and mixed geometry.
use super::*;
use glam::Vec2;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Shared by the paged DAG and static proxy caches. Bump when the same
/// source mesh can produce a different cut without a binary format change.
pub const SIMPLIFICATION_REVISION: u32 = 11;
const NORMAL_SEAM_SQ: f32 = 0.0001;

mod fit;
use fit::{Fit, Volume};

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

/// Exporters split coincident vertices at UV or normal discontinuities.
/// Tolerate quantization noise (~0.6 degrees for unit normals). World-space
/// projection can ignore UV seams, never hard normals or packed attributes.
pub(super) fn simplification_vertices(mesh: &MeshAsset, world_uv: bool) -> Vec<u32> {
    if !mesh.joints.is_empty() || !mesh.weights.is_empty() {
        return Vec::new();
    }
    let preserve_uv = !world_uv
        || mesh
            .flags
            .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);
    let mut first = HashMap::with_capacity(mesh.positions.len());
    let bits = |x: f32| if x == 0. { 0 } else { x.to_bits() };
    mesh.positions
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let uv = mesh
                .uvs
                .get(i)
                .filter(|_| preserve_uv)
                .map(|uv| uv.map(bits));
            let j = *first.entry((p.map(bits), uv)).or_insert(i);
            let normal = |k| mesh.normals.get(k).copied().map(Vec3::from_array);
            match (normal(i), normal(j)) {
                (Some(a), Some(b)) if a.distance_squared(b) <= NORMAL_SEAM_SQ => j as u32,
                (None, None) => j as u32,
                _ => i as u32,
            }
        })
        .collect()
}

/// Within a chart the geometry solver fits continuous attributes. Topology
/// locks authored UV seams and hard normals before edge selection.
#[derive(Clone, Copy)]
struct Vertex {
    pos: Vec3,
    n: Vec3,
    uv: Vec2,
}

#[derive(Clone, Copy)]
struct Metric<'a> {
    mesh: &'a MeshAsset,
    surface: Option<&'a crate::BakeSurface>,
    world_uv: bool,
}
impl Metric<'_> {
    fn vertex(self, i: usize) -> Vertex {
        let n = self
            .mesh
            .normals
            .get(i)
            .copied()
            .map_or(Vec3::ZERO, Vec3::from);
        let uv = if self.world_uv {
            Vec2::ZERO
        } else {
            self.mesh.uvs.get(i).copied().map_or(Vec2::ZERO, Vec2::from)
        };
        Vertex {
            pos: self.mesh.positions[i].into(),
            n,
            uv,
        }
    }
}

#[cfg(test)]
pub(super) fn simplify_group_qem(
    positions: &[[f32; 3]],
    group_tris: &[[u32; 3]],
    locked: &HashSet<u32>,
    target: usize,
) -> (Vec<[u32; 3]>, f32) {
    let mut m = crate::primitives::unit_cube();
    m.positions = positions.to_vec();
    m.normals.clear();
    m.uvs.clear();
    simplify(
        Metric {
            mesh: &m,
            surface: None,
            world_uv: false,
        },
        group_tris,
        locked,
        target,
        None,
    )
}

/// A representation switch needs a world-space displacement bound. Track the
/// radius of the accumulated source vertices around every live endpoint. The
/// cluster baker keeps its existing quadric error metric and pays no extra storage.
pub fn simplify_static_mesh(
    mesh: &MeshAsset,
    world_uv: bool,
    surface: Option<&crate::BakeSurface>,
    target: usize,
    max_triangles: usize,
    max_displacement: f32,
) -> Option<(Vec<[u32; 3]>, f32)> {
    if !mesh.joints.is_empty() || !mesh.weights.is_empty() || !mesh.indices.len().is_multiple_of(3)
    {
        return None;
    }
    let map = simplification_vertices(mesh, world_uv);
    let mut triangles = Vec::with_capacity(mesh.indices.len() / 3);
    for ids in mesh.indices.chunks_exact(3) {
        triangles.push([
            *map.get(ids[0] as usize)?,
            *map.get(ids[1] as usize)?,
            *map.get(ids[2] as usize)?,
        ]);
    }
    let (after, limit) = simplify(
        Metric {
            mesh,
            surface,
            world_uv,
        },
        &triangles,
        &HashSet::new(),
        target,
        Some(max_displacement),
    );
    // Do not build two surface trees for a template that cannot be used.
    if after.is_empty() || after.len() > max_triangles {
        return None;
    }
    let (stats, loss) = super::quality::triangle_loss(
        mesh,
        surface,
        &triangles,
        &after,
        (mesh.bounds_center, [mesh.bounds_radius; 3]),
        mesh.bounds_radius * 0.035,
    );
    if !stats.acceptable(surface.map_or(0., crate::BakeSurface::sensitivity)) {
        return None;
    }
    let bound = super::surface::bound(&mesh.positions, &triangles, &after, limit);
    Some((after, bound + loss))
}
/// The HLOD template path references the original mesh. Only DAG parents
/// own a vertex stream in which a new position can safely be allocated.
pub(super) struct Reduction {
    pub triangles: Vec<[u32; 3]>,
    pub error: f32,
    generated: Vec<(Vertex, u32)>,
}

impl Reduction {
    pub fn commit(self, mesh: &mut MeshAsset) -> Vec<[u32; 3]> {
        if self.generated.is_empty() {
            return self.triangles;
        }
        let count = mesh.positions.len();
        let skin = mesh.has_skin_stream();
        mesh.normals.resize(count, [0., 1., 0.]);
        mesh.uvs.resize(count, [0.; 2]);
        for (v, src) in self.generated {
            mesh.positions.push(v.pos.to_array());
            mesh.normals.push(v.n.to_array());
            mesh.uvs.push(v.uv.to_array());
            if skin {
                mesh.joints.push(mesh.joints[src as usize]);
                mesh.weights.push(mesh.weights[src as usize]);
            }
        }
        self.triangles
    }
}

pub(super) fn reduce_patch(
    mesh: &MeshAsset,
    faces: &[[u32; 3]],
    locked: &HashSet<u32>,
    target: usize,
) -> Reduction {
    // Packed UVs are discrete payloads. Interpolating them can change the
    // selected material, even when two positions lie on the same plane.
    let movable = !mesh
        .flags
        .contains(crate::types::MeshFlags::UV_BAKED_VERTEX_ATTRS);
    solve(
        Metric {
            mesh,
            surface: None,
            world_uv: false,
        },
        faces,
        locked,
        target,
        None,
        movable,
    )
}

fn simplify(
    metric: Metric<'_>,
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
    max_displacement: Option<f32>,
) -> (Vec<[u32; 3]>, f32) {
    let cut = solve(
        metric,
        group_tris,
        locked_global_verts,
        target_tris,
        max_displacement,
        false,
    );
    (cut.triangles, cut.error)
}

struct EdgeRing {
    faces: Vec<(usize, usize, bool)>,
    neighbours: Vec<usize>,
    opposite: Vec<(usize, usize)>,
    area: f32,
}

impl EdgeRing {
    fn new() -> Self {
        Self {
            faces: Vec::new(),
            neighbours: Vec::new(),
            opposite: Vec::new(),
            area: 0.,
        }
    }

    // Gather both one-rings. Moving to a fresh point also changes the
    // triangles incident only to the destination.
    fn gather(
        &mut self,
        ends: [usize; 2],
        adjacency: &[Vec<usize>],
        alive: &[bool],
        faces: &[[usize; 3]],
        vertices: &[Vertex],
    ) -> bool {
        self.faces.clear();
        self.neighbours.clear();
        self.opposite.clear();
        self.area = 0.;
        let mut common = 0;
        let mut removed = 0;
        for (k, &id) in ends.iter().enumerate() {
            let other = ends[1 - k];
            for &ti in &adjacency[id] {
                if !alive[ti] {
                    continue;
                }
                let t = faces[ti];
                let collapsed = t.contains(&other);
                for &i in &t {
                    if i == id || i == other {
                        continue;
                    }
                    if k == 0 {
                        if !self.neighbours.contains(&i) {
                            self.neighbours.push(i);
                        }
                    } else if let Some(slot) = self.neighbours.iter().position(|&x| x == i) {
                        self.neighbours.swap_remove(slot);
                        common += 1;
                    }
                }
                if collapsed && k == 1 {
                    continue;
                }
                let Some(corner) = t.iter().position(|&i| i == id) else {
                    return false;
                };
                if collapsed {
                    removed += 1;
                } else {
                    let a = t[(corner + 1) % 3];
                    let b = t[(corner + 2) % 3];
                    let edge = (a.min(b), a.max(b));
                    // A tetrahedron passes the common-neighbour count but
                    // collapsing its edge creates two coincident triangles.
                    if self.opposite.contains(&edge) {
                        return false;
                    }
                    self.opposite.push(edge);
                }
                self.faces.push((ti, corner, collapsed));
                let [a, b, c] = t.map(|i| vertices[i].pos);
                self.area += (b - a).cross(c - a).length();
            }
        }
        common == 2 && removed == 2 && self.area > 0.
    }

    fn volume(&self, faces: &[[usize; 3]], vertices: &[Vertex], a: Vec3, b: Vec3) -> Volume {
        let mid = (a.as_dvec3() + b.as_dvec3()) * 0.5;
        let mut volume = Volume::default();
        for &(ti, corner, removed) in &self.faces {
            volume.add(faces[ti].map(|i| vertices[i].pos), mid, corner, removed);
        }
        volume
    }

    fn accepts(
        &self,
        faces: &[[usize; 3]],
        vertices: &[Vertex],
        normals: &[Vec3],
        new: Vertex,
        normal_limit: f32,
    ) -> bool {
        if !new.pos.is_finite() || !new.n.is_finite() || !new.uv.is_finite() {
            return false;
        }
        let mut area = 0.;
        for &(ti, k, removed) in &self.faces {
            if removed {
                continue;
            }
            let t = faces[ti];
            let a = vertices[t[k]];
            let b = vertices[t[(k + 1) % 3]];
            let c = vertices[t[(k + 2) % 3]];
            let edge = c.pos - b.pos;
            let before = edge.cross(a.pos - b.pos);
            let after = edge.cross(new.pos - b.pos);
            let len = after.length();
            if before.dot(after) <= 0. || normals[ti].dot(after) < normal_limit * len {
                return false;
            }
            let uv_edge = c.uv - b.uv;
            let was = uv_edge.perp_dot(a.uv - b.uv);
            if was.abs() > 1e-7 && was * uv_edge.perp_dot(new.uv - b.uv) <= 0. {
                return false;
            }
            area += len;
        }
        // Limit both shrinkage of thin disconnected patches and expansion
        // from ill-conditioned tangents. A rigid planar collapse preserves area.
        (area - self.area).abs() <= 0.12 * self.area
    }
}

fn solve(
    metric: Metric<'_>,
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
    max_displacement: Option<f32>,
    movable: bool,
) -> Reduction {
    let unchanged = || Reduction {
        triangles: group_tris.to_vec(),
        error: 0.,
        generated: Vec::new(),
    };
    if group_tris.len() <= target_tris || group_tris.len() <= 4 {
        return unchanged();
    }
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

    let positions = &metric.mesh.positions;
    let priority = metric.surface.map_or(0., crate::BakeSurface::sensitivity);
    let mut vertices = l2g
        .iter()
        .map(|&g| metric.vertex(g as usize))
        .collect::<Vec<_>>();
    // Only the static HLOD template pass samples a material. Its endpoint
    // indices are stable. CLOD never allocates or consults this table.
    let samples = metric.surface.map(|surface| {
        debug_assert!(!movable);
        vertices
            .iter()
            .map(|v| surface.sample(v.uv))
            .collect::<Vec<_>>()
    });
    let nv = l2g.len();
    let mut locked = vec![false; nv];
    let mut flat = vec![false; nv];
    let mut edge_use: HashMap<(usize, usize), u32> = HashMap::with_capacity(local_tris.len() * 2);
    let mut fits = vec![Fit::default(); nv];
    let mut normals = Vec::with_capacity(local_tris.len());
    let mut adj_tris: Vec<Vec<usize>> = vec![Vec::new(); nv];

    for (ti, &t) in local_tris.iter().enumerate() {
        let p0 = Vec3::from_array(positions[l2g[t[0]] as usize]);
        let p1 = Vec3::from_array(positions[l2g[t[1]] as usize]);
        let p2 = Vec3::from_array(positions[l2g[t[2]] as usize]);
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

    let mut displacement = max_displacement.map(|_| vec![0_f32; nv]);
    let mut remap: Vec<usize> = (0..nv).collect();
    let find = |remap: &mut [usize], mut x: usize| -> usize {
        while remap[x] != x {
            remap[x] = remap[remap[x]];
            x = remap[x];
        }
        x
    };

    let candidate = |a: usize, b: usize, fit: &[Fit], values: &[Vertex]| {
        let va = values[a];
        let vb = values[b];
        let angle = va.n.distance_squared(vb.n);
        let pin_a = locked[a] || flat[a] && (!flat[b] || angle > NORMAL_SEAM_SQ);
        let pin_b = locked[b] || flat[b] && (!flat[a] || angle > NORMAL_SEAM_SQ);
        if pin_a && pin_b {
            return None;
        }
        let mut sum = fit[a];
        sum.add(&fit[b]);
        let q = if movable { sum.metric() } else { sum.geometry };
        let ca = q.eval(va.pos);
        let cb = q.eval(vb.pos);
        let keep_v = pin_b || (!pin_a && cb < ca);
        let can_move = movable && !pin_a && !pin_b;
        let mut cost = if keep_v { cb } else { ca };
        if can_move {
            cost = cost.min(q.eval((va.pos + vb.pos) * 0.5));
        }
        let texel = (va.uv - vb.uv).length_squared().min(1.);
        let contrast = samples.as_ref().map_or(0., |s| s[a].difference(&s[b]));
        let change = (0.04 + priority * 0.14) * angle + 0.015 * texel + 0.15 * contrast * contrast;
        Some(CollapseCandidate {
            cost: cost.max(0.)
                + f64::from(va.pos.distance_squared(vb.pos)) * (0.0025 + f64::from(change)),
            u: a,
            v: b,
            keep_v,
            can_move,
        })
    };
    let mut heap = BinaryHeap::with_capacity(edge_use.len());
    for (&(a, b), &uses) in &edge_use {
        if uses == 2
            && let Some(edge) = candidate(a, b, &fits, &vertices)
        {
            heap.push(edge);
        }
    }
    let mut tri_alive = vec![true; local_tris.len()];
    let mut alive_count = local_tris.len();
    let mut max_err_sq = 0.0f64;
    let mut moved = vec![false; nv];
    let mut ring = EdgeRing::new();
    while alive_count > target_tris {
        let Some(cand) = heap.pop() else {
            break;
        };
        let ru = find(&mut remap, cand.u);
        let rv = find(&mut remap, cand.v);
        if ru == rv {
            continue;
        }
        let Some(current) = candidate(ru, rv, &fits, &vertices) else {
            continue;
        };
        if current.cost > cand.cost {
            heap.push(current);
            continue;
        }
        let (dst, src) = if current.keep_v { (rv, ru) } else { (ru, rv) };
        let a = vertices[dst];
        let b = vertices[src];
        if let (Some(radii), Some(limit)) = (&displacement, max_displacement)
            && radii[src] + b.pos.distance(a.pos) > limit
        {
            continue;
        }
        if !ring.gather([dst, src], &adj_tris, &tri_alive, &local_tris, &vertices) {
            continue;
        }
        let mut merged = fits[dst];
        merged.add(&fits[src]);
        let accept = |v| ring.accepts(&local_tris, &vertices, &normals, v, 0.5 + priority * 0.3);
        // New vertices in a common skin chart can copy the palette exactly.
        // Across a joint transition use an original endpoint instead.
        let same_skin = || {
            let i = l2g[dst] as usize;
            let j = l2g[src] as usize;
            metric.mesh.joints.get(i) == metric.mesh.joints.get(j)
                && metric.mesh.weights.get(i) == metric.mesh.weights.get(j)
        };
        let mut chosen = None;
        if current.can_move && same_skin() {
            let volume = ring.volume(&local_tris, &vertices, a.pos, b.pos);
            let mid = (a.pos + b.pos) * 0.5;
            let edge_sq = a.pos.distance_squared(b.pos);
            for p in merged.metric().proposals(a.pos, b.pos, volume) {
                if p.distance_squared(mid) > edge_sq || !p.is_finite() {
                    continue;
                }
                let v = merged.reconstruct(p, a, b);
                if accept(v) {
                    chosen = Some(v);
                    break;
                }
            }
        }
        if let Some(v) = chosen {
            vertices[dst] = v;
            moved[dst] = true;
        } else if !accept(a) {
            continue;
        }
        let p = vertices[dst].pos;
        max_err_sq = max_err_sq.max(merged.geometry.eval(p));
        if let Some(radii) = &mut displacement {
            radii[dst] = radii[dst].max(radii[src] + b.pos.distance(p));
        }
        remap[src] = dst;
        fits[dst] = merged;
        for ti in std::mem::take(&mut adj_tris[src]) {
            if !tri_alive[ti] {
                continue;
            }
            let t = &mut local_tris[ti];
            if t.contains(&dst) {
                tri_alive[ti] = false;
                alive_count -= 1;
            } else {
                for v in t.iter_mut() {
                    if *v == src {
                        *v = dst;
                    }
                }
                adj_tris[dst].push(ti);
            }
        }
    }
    let mut generated = Vec::new();
    for i in 0..nv {
        if moved[i] && remap[i] == i {
            let idx = metric.mesh.positions.len() + generated.len();
            generated.push((vertices[i], l2g[i]));
            l2g[i] = u32::try_from(idx).expect("DAG vertex index exceeds u32");
        }
    }
    let mut out = Vec::with_capacity(alive_count);
    for (ti, &alive) in tri_alive.iter().enumerate() {
        if !alive {
            continue;
        }
        let t = local_tris[ti];
        let a = find(&mut remap, t[0]);
        let b = find(&mut remap, t[1]);
        let c = find(&mut remap, t[2]);
        if a != b && b != c && c != a {
            out.push([l2g[a], l2g[b], l2g[c]]);
        }
    }
    if out.is_empty() {
        return unchanged();
    }
    let error = displacement.map_or_else(
        || max_err_sq.sqrt() as f32,
        |r| r.into_iter().fold(0_f32, f32::max),
    );
    Reduction {
        triangles: out,
        error,
        generated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_bevel_does_not_bend_the_shading_of_a_flat_panel() {
        // Only the middle column has free endpoints. Pure point-to-plane
        // cost would replace the top of the panel with the first bevel row.
        let mut mesh = crate::primitives::unit_cube();
        mesh.positions.clear();
        mesh.normals.clear();
        mesh.uvs.clear();
        let mut triangles = vec![];
        for (row, (y, z, tilt)) in [
            (0., 0., 0.),
            (1., 0., 0.),
            (1.012, -0.003, 0.5),
            (1.024, -0.012, 1.),
        ]
        .into_iter()
        .enumerate()
        {
            for column in 0..3 {
                mesh.positions.push([column as f32 - 1., y, z]);
                mesh.normals
                    .push(Vec3::new(0., tilt, 1.).normalize().to_array());
                if row < 3 && column < 2 {
                    let a = 3 * row as u32 + column;
                    triangles.extend([[a, a + 1, a + 3], [a + 1, a + 4, a + 3]]);
                }
            }
        }
        let reduce = |mesh: &MeshAsset, target, limit| {
            let metric = Metric {
                mesh,
                surface: None,
                world_uv: false,
            };
            simplify(metric, &triangles, &HashSet::new(), target, limit).0
        };
        for limit in [None, Some(0.02)] {
            let cut = reduce(&mesh, 10, limit);
            assert_eq!(cut.len(), 10, "still simplify the bevel");
            assert!(
                cut.iter().flatten().any(|&i| i == 4),
                "lost the planar endpoint"
            );
            assert!(!cut.iter().flatten().any(|&i| i == 7));
        }
        // If the entire strip is planar both interior vertices can go.
        mesh.normals.fill(Vec3::Z.to_array());
        for p in &mut mesh.positions {
            p[2] = 0.;
        }
        assert_eq!(reduce(&mesh, 8, None).len(), 8);
    }

    #[test]
    fn repeated_collapses_reprice_edges_and_keep_orientation() {
        // Curved strip with deliberately uneven tessellation.
        let n = 24u32;
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        for z in 0..=n {
            for x in 0..=n {
                let u = (x as f32 / n as f32).powi(2);
                let v = z as f32 / n as f32;
                positions.push([u, 0.05 * (6. * u).sin() * (5. * v).cos(), v]);
                if x < n && z < n {
                    let a = z * (n + 1) + x;
                    triangles.extend([[a, a + n + 1, a + 1], [a + 1, a + n + 1, a + n + 2]]);
                }
            }
        }
        let simplify =
            || simplify_group_qem(&positions, &triangles, &HashSet::new(), triangles.len() / 2);
        let (cut, error) = simplify();
        assert_eq!(cut, simplify().0);
        assert!(cut.len() <= triangles.len() / 2);
        assert!(error < 0.021, "smooth patch error {error}");
        for tri in cut {
            let [a, b, c] = tri.map(|i| Vec3::from_array(positions[i as usize]));
            assert!((b - a).cross(c - a).y > 0.);
        }
    }

    #[test]
    fn a_free_plane_reconstructs_uv_and_preserves_all_edges_and_skin() {
        let mut m = crate::primitives::unit_cube();
        m.positions.clear();
        m.uvs.clear();
        m.normals.clear();
        let mut tris = Vec::new();
        for y in 0..=10 {
            for x in 0..=10 {
                let u = x as f32 * 0.1;
                let v = y as f32 * 0.1;
                m.positions.push([u, v, 0.]);
                m.normals.push([0., 0., 1.]);
                m.uvs.push([u, v]);
                if x < 10 && y < 10 {
                    let a = y * 11 + x;
                    tris.extend([[a, a + 1, a + 11], [a + 1, a + 12, a + 11]]);
                }
            }
        }
        let count = m.positions.len();
        m.weights = vec![[1., 0., 0., 0.]; count];
        m.joints = vec![[3, 0, 0, 0]; count];
        let original = m.positions.clone();
        let locked = HashSet::from([60u32]);
        let cut = reduce_patch(&m, &tris, &locked, 104);
        assert!(!cut.generated.is_empty());
        assert!(cut.error < 1e-5);
        let result = cut.commit(&mut m);
        assert!(result.len() <= 104);
        assert_eq!(m.positions[..count], original);
        let used: HashSet<_> = result.iter().flatten().copied().collect();
        for i in 0..count {
            if i % 11 == 0 || i % 11 == 10 || i / 11 == 0 || i / 11 == 10 || i == 60 {
                assert!(used.contains(&(i as u32)));
            }
        }
        for i in count..m.positions.len() {
            let [x, y, z] = m.positions[i];
            assert!(x.is_finite() && y.is_finite() && z.abs() < 1e-5);
            assert!(Vec2::from(m.uvs[i]).abs_diff_eq(Vec2::new(x, y), 1e-5));
            assert_eq!(m.normals[i], [0., 0., 1.]);
            assert_eq!(m.joints[i], [3, 0, 0, 0]);
            assert_eq!(m.weights[i], [1., 0., 0., 0.]);
        }
        assert!(result.into_iter().all(|t| {
            let [a, b, c] = t.map(|i| Vec3::from(m.positions[i as usize]));
            (b - a).cross(c - a).z > 0.
        }));
    }

    #[test]
    fn volume_constrained_sphere_keeps_area_and_has_finite_new_vertices() {
        let mut mesh = crate::primitives::uv_sphere(24, 18);
        let tris: Vec<_> = mesh
            .indices
            .chunks_exact(3)
            .map(|t| [t[0], t[1], t[2]])
            .collect();
        let measure = |vertices: &[[f32; 3]], faces: &[[u32; 3]]| {
            let mut area = 0.;
            let mut volume = 0.;
            for &face in faces {
                let [a, b, c] = face.map(|i| Vec3::from(vertices[i as usize]).as_dvec3());
                area += (b - a).cross(c - a).length();
                volume += a.dot(b.cross(c));
            }
            (area, volume)
        };
        let (a, v) = measure(&mesh.positions, &tris);
        let reduced = reduce_patch(&mesh, &tris, &HashSet::new(), tris.len() / 2);
        assert!(reduced.error.is_finite() && reduced.error > 0.);
        assert!(!reduced.generated.is_empty());
        let faces = reduced.commit(&mut mesh);
        let (area, volume) = measure(&mesh.positions, &faces);
        assert!(faces.len() * 10 <= tris.len() * 6);
        assert!(
            (volume / v - 1.).abs() < 0.01,
            "volume ratio {}",
            volume / v
        );
        assert!((area / a - 1.).abs() < 0.02, "area ratio {}", area / a);
    }
}
