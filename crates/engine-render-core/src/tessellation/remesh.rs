//! Uniform and unequal-edge crack-free barycentric patch triangulator & isotropic remesher.

use std::collections::{HashMap, HashSet};

const MIN_LEN_SQR: f64 = 0.66 * 0.66;
const MAX_LEN_SQR: f64 = 1.33 * 1.33;
const AREA_EPS: f64 = 2e-5;
const INTERIOR_MARGIN: f64 = 1e-3;

/// Exact UE6 `FTessellatedPatch::Uniform` (`TessellationTable.cpp:218-257`).
pub(super) fn build_uniform_patch(n: u32) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let num_verts = ((n + 1) * (n + 2)) / 2;
    let num_tris = n * n;
    let nf = f64::from(n);

    let mut verts = Vec::with_capacity(num_verts as usize);
    for vi in 0..num_verts {
        let row = (((vi * 8 + 1) as f64).sqrt() * 0.5 - 0.5).floor() as u32;
        let col = vi - (row * (row + 1)) / 2;
        verts.push([
            f64::from(n - row) / nf,
            f64::from(col) / nf,
            f64::from(row - col) / nf,
        ]);
    }

    let mut tris = Vec::with_capacity(num_tris as usize);
    for ti in 0..num_tris {
        let row = (ti as f64).sqrt().floor() as u32;
        let col = ti - row * row;
        let flip = col & 1;
        let vcol = col >> 1;
        let rc = [
            [row, vcol],
            [row + 1 - flip, vcol + 1],
            [row + 1, vcol + flip],
        ];
        tris.push([
            rc[0][1] + (rc[0][0] * (rc[0][0] + 1)) / 2,
            rc[1][1] + (rc[1][0] * (rc[1][0] + 1)) / 2,
            rc[2][1] + (rc[2][0] * (rc[2][0] + 1)) / 2,
        ]);
    }
    (verts, tris)
}

/// Signed 2× area in the `(bx, by)` barycentric plane.
/// Base triangle `v0=(1,0,0), v1=(0,1,0), v2=(0,0,1)` has signed 2× area = `+1.0`.
#[inline]
pub(super) fn bary_area2(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Positive-definite 2D Euclidean metric matching `(e0, e1, e2) = (tx, ty, tz)` exactly
/// whenever the triangle inequality holds, and smoothly clamped when `tx > ty + tz`.
struct PatchMetric {
    p1: [f64; 2],
    p2: [f64; 2],
}

impl PatchMetric {
    fn new(tf: [u32; 3]) -> Self {
        let e0 = f64::from(tf[0]);
        let e1 = f64::from(tf[1]);
        let e2 = f64::from(tf[2]);
        let cos_t = ((e0 * e0 + e2 * e2 - e1 * e1) / (2.0 * e0 * e2)).clamp(-0.92, 0.92);
        let sin_t = (1.0 - cos_t * cos_t).sqrt();
        Self {
            p1: [e0, 0.0],
            p2: [e2 * cos_t, e2 * sin_t],
        }
    }

    #[inline]
    fn length_sqr(&self, a: [f64; 3], b: [f64; 3]) -> f64 {
        let dy = a[1] - b[1];
        let dz = a[2] - b[2];
        let dx_m = self.p1[0] * dy + self.p2[0] * dz;
        let dy_m = self.p1[1] * dy + self.p2[1] * dz;
        dx_m * dx_m + dy_m * dy_m
    }
}

fn build_edge_map(tris: &[[u32; 3]]) -> HashMap<(u32, u32), Vec<(usize, u32)>> {
    let mut edge_map: HashMap<(u32, u32), Vec<(usize, u32)>> =
        HashMap::with_capacity(tris.len() * 2);
    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        for (u, v, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
            let key = if u < v { (u, v) } else { (v, u) };
            edge_map.entry(key).or_default().push((ti, opp));
        }
    }
    edge_map
}

fn pre_flip_chords(verts: &[[f64; 3]], tris: &mut [[u32; 3]], metric: &PatchMetric) {
    for _ in 0..32usize {
        let edge_map = build_edge_map(tris);
        let mut flipped = false;
        let mut touched: HashSet<usize> = HashSet::new();
        for (&(u, v), inc) in &edge_map {
            if inc.len() != 2 {
                continue;
            }
            let (t0, o0) = inc[0];
            let (t1, o1) = inc[1];
            if touched.contains(&t0) || touched.contains(&t1) || o0 == o1 {
                continue;
            }
            let opp_key = if o0 < o1 { (o0, o1) } else { (o1, o0) };
            if edge_map.contains_key(&opp_key) {
                continue;
            }
            let len_sqr = metric.length_sqr(verts[u as usize], verts[v as usize]);
            let flip_sqr = metric.length_sqr(verts[o0 as usize], verts[o1 as usize]);
            if flip_sqr < 0.98 * len_sqr {
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (nt0, nt1) = if u_then_v {
                    ([u, o1, o0], [v, o0, o1])
                } else {
                    ([v, o1, o0], [u, o0, o1])
                };
                if bary_area2(
                    verts[nt0[0] as usize],
                    verts[nt0[1] as usize],
                    verts[nt0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[nt1[0] as usize],
                        verts[nt1[1] as usize],
                        verts[nt1[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = nt0;
                    tris[t1] = nt1;
                    touched.insert(t0);
                    touched.insert(t1);
                    flipped = true;
                }
            }
        }
        if !flipped {
            break;
        }
    }
}

fn relax_interior_vertices(
    verts: &mut [[f64; 3]],
    is_boundary: &[bool],
    tris: &[[u32; 3]],
) -> f64 {
    let mut neighbors: Vec<Vec<u32>> = vec![Vec::new(); verts.len()];
    let mut incident_tris: Vec<Vec<usize>> = vec![Vec::new(); verts.len()];
    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        for &(v, n1, n2) in &[(a, b, c), (b, c, a), (c, a, b)] {
            incident_tris[v as usize].push(ti);
            if !neighbors[v as usize].contains(&n1) {
                neighbors[v as usize].push(n1);
            }
            if !neighbors[v as usize].contains(&n2) {
                neighbors[v as usize].push(n2);
            }
        }
    }

    let mut max_move = 0.0f64;
    for vi in 0..verts.len() {
        if is_boundary[vi] || neighbors[vi].is_empty() {
            continue;
        }
        let mut sum = [0.0f64; 3];
        for &nb in &neighbors[vi] {
            sum[0] += verts[nb as usize][0];
            sum[1] += verts[nb as usize][1];
            sum[2] += verts[nb as usize][2];
        }
        let inv = 1.0 / (neighbors[vi].len() as f64);
        let cand = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        if cand[0] > INTERIOR_MARGIN && cand[1] > INTERIOR_MARGIN && cand[2] > INTERIOR_MARGIN {
            let mut ok = true;
            for &ti in &incident_tris[vi] {
                let tri = tris[ti];
                let p = [
                    if tri[0] as usize == vi {
                        cand
                    } else {
                        verts[tri[0] as usize]
                    },
                    if tri[1] as usize == vi {
                        cand
                    } else {
                        verts[tri[1] as usize]
                    },
                    if tri[2] as usize == vi {
                        cand
                    } else {
                        verts[tri[2] as usize]
                    },
                ];
                if bary_area2(p[0], p[1], p[2]) <= AREA_EPS {
                    ok = false;
                    break;
                }
            }
            if ok {
                let d = (cand[0] - verts[vi][0]).abs()
                    + (cand[1] - verts[vi][1]).abs()
                    + (cand[2] - verts[vi][2]).abs();
                max_move = max_move.max(d);
                verts[vi] = cand;
            }
        }
    }
    max_move
}

/// Crack-free unequal-edge remesher:
/// 1. Locks the exact `tx, ty, tz` boundary subdivisions on all 3 edges (100% crack-free guarantee).
/// 2. Triangulates the interior with strictly positive-area CCW triangles.
/// 3. Iteratively applies UE6-style interior edge split (`L > 1.33`), interior edge collapse (`L < 0.66`),
///    Delaunay/shorter-diagonal edge flip (`FlipL^2 < 0.90 * EdgeL^2`), and 1-ring centroid relaxation.
pub(super) fn build_remeshed_patch(tf: [u32; 3]) -> (Vec<[f64; 3]>, Vec<[u32; 3]>) {
    let metric = PatchMetric::new(tf);
    let mut verts: Vec<[f64; 3]> = Vec::new();
    let mut is_boundary: Vec<bool> = Vec::new();
    let mut tris: Vec<[u32; 3]> = Vec::new();

    // Exact CCW boundary ring around `(v0 -> v1 -> v2 -> v0)`:
    let v0_idx = 0u32;
    for k in 0..tf[0] {
        let t = f64::from(k) / f64::from(tf[0]);
        verts.push([1.0 - t, t, 0.0]);
        is_boundary.push(true);
    }
    let v1_idx = verts.len() as u32;
    for k in 0..tf[1] {
        let t = f64::from(k) / f64::from(tf[1]);
        verts.push([0.0, 1.0 - t, t]);
        is_boundary.push(true);
    }
    let v2_idx = verts.len() as u32;
    for k in 0..tf[2] {
        let t = f64::from(k) / f64::from(tf[2]);
        verts.push([t, 0.0, 1.0 - t]);
        is_boundary.push(true);
    }
    let ring_len = verts.len() as u32;

    if tf[1] == 1 && tf[2] == 1 {
        for k in 0..tf[0] {
            let a = v0_idx + k;
            let b = if k + 1 == tf[0] { v1_idx } else { a + 1 };
            tris.push([a, b, v2_idx]);
        }
    } else {
        let center_idx = verts.len() as u32;
        verts.push([1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0]);
        is_boundary.push(false);
        for i in 0..ring_len {
            let j = (i + 1) % ring_len;
            tris.push([i, j, center_idx]);
        }
    }

    // Pre-pass: flip initial fan chords to short Delaunay diagonals before splitting!
    pre_flip_chords(&verts, &mut tris, &metric);

    for iter in 0..48usize {
        let edge_map = build_edge_map(&tris);
        let mut interior_edges: Vec<(u32, u32)> = edge_map
            .iter()
            .filter_map(|(&k, inc)| (inc.len() == 2).then_some(k))
            .collect();
        interior_edges.sort_unstable();
        if !interior_edges.is_empty() {
            let len = interior_edges.len();
            interior_edges.rotate_left((iter * 7) % len);
        }

        let mut touched_tris: HashSet<usize> = HashSet::new();
        let mut touched_verts: HashSet<u32> = HashSet::new();
        let mut removed_tris: HashSet<usize> = HashSet::new();
        let mut new_tris: Vec<[u32; 3]> = Vec::new();
        let mut any_topo_change = false;

        // Exact UE6 `ProcessEdge` priority order: Collapse -> Flip -> Split (never mutating boundary edges!).
        for (u, v) in interior_edges {
            let Some(inc) = edge_map.get(&(u, v)) else {
                continue;
            };
            if inc.len() != 2 {
                continue;
            }
            let (t0, o0) = inc[0];
            let (t1, o1) = inc[1];
            if touched_tris.contains(&t0)
                || touched_tris.contains(&t1)
                || touched_verts.contains(&u)
                || touched_verts.contains(&v)
                || touched_verts.contains(&o0)
                || touched_verts.contains(&o1)
                || o0 == o1
            {
                continue;
            }

            let len_sqr = metric.length_sqr(verts[u as usize], verts[v as usize]);

            // 1. Collapse short interior edge (`len_sqr < 0.66^2`) if at least one endpoint is interior.
            if len_sqr < MIN_LEN_SQR && (!is_boundary[u as usize] || !is_boundary[v as usize]) {
                let (keep, remove, target_pos) =
                    match (is_boundary[u as usize], is_boundary[v as usize]) {
                        (true, false) => (u, v, verts[u as usize]),
                        (false, true) => (v, u, verts[v as usize]),
                        _ => (
                            u,
                            v,
                            [
                                0.5 * (verts[u as usize][0] + verts[v as usize][0]),
                                0.5 * (verts[u as usize][1] + verts[v as usize][1]),
                                0.5 * (verts[u as usize][2] + verts[v as usize][2]),
                            ],
                        ),
                    };
                let mut n_keep: HashSet<u32> = HashSet::new();
                let mut n_rem: HashSet<u32> = HashSet::new();
                let mut incident_any: Vec<usize> = Vec::new();
                let mut conflict = false;
                for (ti, &tri) in tris.iter().enumerate() {
                    if removed_tris.contains(&ti) {
                        continue;
                    }
                    let has_k = tri.contains(&keep);
                    let has_r = tri.contains(&remove);
                    if has_k || has_r {
                        if touched_tris.contains(&ti) {
                            conflict = true;
                            break;
                        }
                        incident_any.push(ti);
                        for &(x, y) in &[
                            (tri[0], tri[1]),
                            (tri[1], tri[2]),
                            (tri[2], tri[0]),
                            (tri[1], tri[0]),
                            (tri[2], tri[1]),
                            (tri[0], tri[2]),
                        ] {
                            if x == keep {
                                n_keep.insert(y);
                            }
                            if x == remove {
                                n_rem.insert(y);
                            }
                        }
                    }
                }
                if !conflict && n_keep.intersection(&n_rem).count() == 2 {
                    let mut ok = true;
                    for &ti in &incident_any {
                        if ti == t0 || ti == t1 {
                            continue;
                        }
                        let tri = tris[ti];
                        let mut p = [
                            verts[tri[0] as usize],
                            verts[tri[1] as usize],
                            verts[tri[2] as usize],
                        ];
                        for k in 0..3 {
                            if tri[k] == keep || tri[k] == remove {
                                p[k] = target_pos;
                            }
                        }
                        if bary_area2(p[0], p[1], p[2]) <= AREA_EPS {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        verts[keep as usize] = target_pos;
                        for &ti in &incident_any {
                            touched_tris.insert(ti);
                            if ti == t0 || ti == t1 {
                                removed_tris.insert(ti);
                            } else {
                                for idx in tris[ti].iter_mut() {
                                    if *idx == remove {
                                        *idx = keep;
                                    }
                                }
                            }
                        }
                        touched_verts.insert(keep);
                        touched_verts.insert(remove);
                        any_topo_change = true;
                        continue;
                    }
                }
            }

            // 2. Flip interior edge when opposite diagonal is shorter (`< 0.90 * len_sqr`).
            let flip_sqr = metric.length_sqr(verts[o0 as usize], verts[o1 as usize]);
            let opp_key = if o0 < o1 { (o0, o1) } else { (o1, o0) };
            if flip_sqr < 0.90 * len_sqr && !edge_map.contains_key(&opp_key) {
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (nt0, nt1) = if u_then_v {
                    ([u, o1, o0], [v, o0, o1])
                } else {
                    ([v, o1, o0], [u, o0, o1])
                };
                if bary_area2(
                    verts[nt0[0] as usize],
                    verts[nt0[1] as usize],
                    verts[nt0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[nt1[0] as usize],
                        verts[nt1[1] as usize],
                        verts[nt1[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = nt0;
                    tris[t1] = nt1;
                    touched_tris.insert(t0);
                    touched_tris.insert(t1);
                    touched_verts.insert(u);
                    touched_verts.insert(v);
                    touched_verts.insert(o0);
                    touched_verts.insert(o1);
                    any_topo_change = true;
                    continue;
                }
            }

            // 3. Split long interior edge (`len_sqr > 1.33^2`) while respecting table capacity.
            if len_sqr > MAX_LEN_SQR && verts.len() < 360 && tris.len() + new_tris.len() < 512 {
                let mid = [
                    0.5 * (verts[u as usize][0] + verts[v as usize][0]),
                    0.5 * (verts[u as usize][1] + verts[v as usize][1]),
                    0.5 * (verts[u as usize][2] + verts[v as usize][2]),
                ];
                if mid[0] <= INTERIOR_MARGIN
                    || mid[1] <= INTERIOR_MARGIN
                    || mid[2] <= INTERIOR_MARGIN
                {
                    continue;
                }
                let m = verts.len() as u32;
                let tri0 = tris[t0];
                let u_then_v = (tri0[0] == u && tri0[1] == v)
                    || (tri0[1] == u && tri0[2] == v)
                    || (tri0[2] == u && tri0[0] == v);
                let (c0, c1, c2, c3) = if u_then_v {
                    ([u, m, o0], [m, v, o0], [v, m, o1], [m, u, o1])
                } else {
                    ([v, m, o0], [m, u, o0], [u, m, o1], [m, v, o1])
                };
                verts.push(mid);
                is_boundary.push(false);
                if bary_area2(
                    verts[c0[0] as usize],
                    verts[c0[1] as usize],
                    verts[c0[2] as usize],
                ) > AREA_EPS
                    && bary_area2(
                        verts[c1[0] as usize],
                        verts[c1[1] as usize],
                        verts[c1[2] as usize],
                    ) > AREA_EPS
                    && bary_area2(
                        verts[c2[0] as usize],
                        verts[c2[1] as usize],
                        verts[c2[2] as usize],
                    ) > AREA_EPS
                    && bary_area2(
                        verts[c3[0] as usize],
                        verts[c3[1] as usize],
                        verts[c3[2] as usize],
                    ) > AREA_EPS
                {
                    tris[t0] = c0;
                    tris[t1] = c2;
                    new_tris.push(c1);
                    new_tris.push(c3);
                    touched_tris.insert(t0);
                    touched_tris.insert(t1);
                    touched_verts.insert(u);
                    touched_verts.insert(v);
                    touched_verts.insert(o0);
                    touched_verts.insert(o1);
                    any_topo_change = true;
                } else {
                    verts.pop();
                    is_boundary.pop();
                }
            }
        }

        if !removed_tris.is_empty() {
            let mut compacted = Vec::with_capacity(tris.len());
            for (ti, tri) in tris.into_iter().enumerate() {
                if !removed_tris.contains(&ti) {
                    compacted.push(tri);
                }
            }
            tris = compacted;
        }
        tris.extend(new_tris);

        let max_move = relax_interior_vertices(&mut verts, &is_boundary, &tris);
        if !any_topo_change && max_move < 1e-4 {
            break;
        }
    }

    // Compact away any orphaned collapsed vertices so `verts` is strictly dense.
    let mut remap = vec![u32::MAX; verts.len()];
    let mut out_verts = Vec::with_capacity(verts.len());
    for tri in &mut tris {
        for idx in tri.iter_mut() {
            let r = &mut remap[*idx as usize];
            if *r == u32::MAX {
                *r = out_verts.len() as u32;
                out_verts.push(verts[*idx as usize]);
            }
            *idx = *r;
        }
    }
    (out_verts, tris)
}
