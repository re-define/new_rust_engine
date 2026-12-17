//! Garland-Heckbert simplification shared by rigid and mixed geometry.
use super::*;

/// Shared by the paged DAG and static proxy caches. Bump when the same
/// source mesh can produce a different cut without a binary format change.
pub const SIMPLIFICATION_REVISION: u32 = 10;
const NORMAL_SEAM_SQ: f32 = 0.0001;

/// Symmetric 4×4 Garland-Heckbert Quadric Error Matrix stored compactly in 10 `f64`s.
#[derive(Clone, Copy, Default)]
struct Quadric {
    m: [f64; 10],
}

impl Quadric {
    fn from_plane(a: f64, b: f64, c: f64, d: f64) -> Self {
        Self {
            m: [
                a * a,
                a * b,
                a * c,
                a * d,
                b * b,
                b * c,
                b * d,
                c * c,
                c * d,
                d * d,
            ],
        }
    }

    fn add(&mut self, other: &Self) {
        for i in 0..10 {
            self.m[i] += other.m[i];
        }
    }

    fn eval(&self, p: Vec3) -> f64 {
        let (x, y, z) = (p.x as f64, p.y as f64, p.z as f64);
        let q = &self.m;
        (q[0] * x * x
            + 2.0 * q[1] * x * y
            + 2.0 * q[2] * x * z
            + 2.0 * q[3] * x
            + q[4] * y * y
            + 2.0 * q[5] * y * z
            + 2.0 * q[6] * y
            + q[7] * z * z
            + 2.0 * q[8] * z
            + q[9])
            .max(0.0)
    }
}

#[derive(Clone, Copy)]
struct CollapseCandidate {
    cost: f64,
    u: usize,
    v: usize,
    keep_v: bool,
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

/// Endpoint cost uses the same attributes as the final material. A seam is
/// locked by topology. Within a chart, interpolation changes are continuous.
#[derive(Clone, Copy)]
struct Vertex {
    n: Vec3,
    uv: Vec2,
    optical: crate::appearance::Sample,
}

#[derive(Clone, Copy)]
pub(super) struct Metric<'a> {
    pub mesh: &'a MeshAsset,
    pub surface: Option<&'a crate::BakeSurface>,
    pub world_uv: bool,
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
        let optical = self.surface.map_or_else(Default::default, |s| s.sample(uv));
        Vertex { n, uv, optical }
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
pub(super) fn simplify(
    metric: Metric<'_>,
    group_tris: &[[u32; 3]],
    locked_global_verts: &HashSet<u32>,
    target_tris: usize,
    max_displacement: Option<f32>,
) -> (Vec<[u32; 3]>, f32) {
    if group_tris.len() <= target_tris || group_tris.len() <= 4 {
        return (group_tris.to_vec(), 0.0);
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
    let vertices = l2g
        .iter()
        .map(|&g| metric.vertex(g as usize))
        .collect::<Vec<_>>();
    let nv = l2g.len();
    let mut locked = vec![false; nv];
    let mut flat = vec![false; nv];
    let mut edge_use: HashMap<(usize, usize), u32> = HashMap::with_capacity(local_tris.len() * 2);
    let mut quadrics = vec![Quadric::default(); nv];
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
            let nn = n / area2;
            let d = -nn.dot(p0);
            let q = Quadric::from_plane(nn.x as f64, nn.y as f64, nn.z as f64, d as f64);
            for k in 0..3 {
                flat[t[k]] |= planar;
                quadrics[t[k]].add(&q);
                adj_tris[t[k]].push(ti);
            }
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

    let pos = |i: usize| Vec3::from_array(positions[l2g[i] as usize]);
    let candidate = |a: usize, b: usize, q: &[Quadric]| {
        let va = vertices[a];
        let vb = vertices[b];
        let angle = va.n.distance_squared(vb.n);
        // Keep a planar endpoint when contracting its bevel. A planar
        // endpoint may still move to another one with the same normal,
        // so this constraint survives chains of collapses without pinning
        // the interior of a tessellated panel.
        let pin_a = locked[a] || flat[a] && (!flat[b] || angle > NORMAL_SEAM_SQ);
        let pin_b = locked[b] || flat[b] && (!flat[a] || angle > NORMAL_SEAM_SQ);
        if pin_a && pin_b {
            return None;
        }
        let mut both = q[a];
        both.add(&q[b]);
        let pa = pos(a);
        let pb = pos(b);
        let ca = both.eval(pa);
        let cb = both.eval(pb);
        let keep_v = pin_b || (!pin_a && cb < ca);
        let cost = if keep_v { cb } else { ca };
        let texel = (va.uv - vb.uv).length_squared().min(1.);
        let contrast = va.optical.difference(&vb.optical);
        let change = (0.04 + priority * 0.14) * angle + 0.015 * texel + 0.15 * contrast * contrast;
        Some(CollapseCandidate {
            cost: cost.max(0.) + f64::from(pa.distance_squared(pb)) * (0.0025 + f64::from(change)),
            u: a,
            v: b,
            keep_v,
        })
    };
    let mut heap = BinaryHeap::with_capacity(edge_use.len());
    for (&(u, v), &uses) in &edge_use {
        if uses == 2
            && let Some(edge) = candidate(u, v, &quadrics)
        {
            heap.push(edge);
        }
    }

    let mut tri_alive = vec![true; local_tris.len()];
    let mut alive_count = local_tris.len();
    let mut max_err_sq = 0.0f64;
    let mut neighbours = Vec::new();
    while alive_count > target_tris {
        let Some(cand) = heap.pop() else { break };
        let ru = find(&mut remap, cand.u);
        let rv = find(&mut remap, cand.v);
        if ru == rv {
            continue;
        }

        // Previous contractions may have moved both endpoints, accumulated
        // more planes, or changed which endpoint must stay fixed. Never
        // collapse a long chain at the original cost of its shortest edge.
        let Some(current) = candidate(ru, rv, &quadrics) else {
            continue;
        };
        if current.cost > cand.cost {
            heap.push(current);
            continue;
        }
        let (dst, src) = if current.keep_v { (rv, ru) } else { (ru, rv) };
        let pdst = pos(dst);
        if let (Some(radii), Some(limit)) = (&displacement, max_displacement)
            && radii[src] + pos(src).distance(pdst) > limit
        {
            continue;
        }

        // Require a live interior edge and the link condition. Reject
        // inversions and collapsed triangles outside the removed edge.
        neighbours.clear();
        let mut common = 0;
        let mut removed = 0;
        let mut valid = true;
        for &ti in &adj_tris[src] {
            if !tri_alive[ti] {
                continue;
            }
            let tri = local_tris[ti];
            for &i in &tri {
                if i != src && i != dst && !neighbours.contains(&i) {
                    neighbours.push(i);
                }
            }
            if tri.contains(&dst) {
                removed += 1;
            } else {
                let normal = |[a, b, c]: [Vec3; 3]| (b - a).cross(c - a);
                let before = normal(tri.map(pos));
                let after = normal(tri.map(|i| if i == src { pdst } else { pos(i) }));
                // Also compare with the original face. Several individually
                // valid turns must not accumulate into a folded sliver.
                let uv_area = |[a, b, c]: [Vec2; 3]| (b - a).perp_dot(c - a);
                let was = uv_area(tri.map(|k| vertices[k].uv));
                let next = uv_area(tri.map(|k| vertices[if k == src { dst } else { k }].uv));
                if before.dot(after) <= 0.
                    || normals[ti].dot(after) < (0.5 + priority * 0.3) * after.length()
                    || (was.abs() > 1e-7 && was * next <= 0.)
                {
                    valid = false;
                    break;
                }
            }
        }
        if !valid || removed != 2 {
            continue;
        }
        for &ti in &adj_tris[dst] {
            if !tri_alive[ti] {
                continue;
            }
            for &i in &local_tris[ti] {
                if let Some(k) = neighbours.iter().position(|&v| v == i) {
                    neighbours.swap_remove(k);
                    common += 1;
                }
            }
        }
        if common != 2 {
            continue;
        }

        let mut q_merged = quadrics[dst];
        q_merged.add(&quadrics[src]);
        max_err_sq = max_err_sq.max(q_merged.eval(pdst));
        if let Some(radii) = &mut displacement {
            radii[dst] = radii[dst].max(radii[src] + pos(src).distance(pdst));
        }
        remap[src] = dst;
        quadrics[dst] = q_merged;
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
        return (group_tris.to_vec(), 0.0);
    }
    let error = displacement.map_or_else(
        || (max_err_sq.sqrt() as f32).max(0.002),
        |r| r.into_iter().fold(0_f32, f32::max),
    );
    (out, error)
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
}
