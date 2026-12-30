//! Stateless ray-triangle, triangle-AABB SAT, and safe reciprocal direction helpers
//! shared by the 3D CSR ray grid and box-clipped voxelizer.

use glam::Vec3;

#[inline(always)]
fn separates(p0: f32, p1: f32, p2: f32, r: f32) -> bool {
    p0.min(p1).min(p2) > r || p0.max(p1).max(p2) < -r
}

/// Exact Möller–Trumbore ray-triangle intersection (double-sided) returning hit distance `t` in `[0, t_max]`.
#[inline]
pub(super) fn intersect_ray_tri(
    orig: Vec3,
    dir: Vec3,
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    t_max: f32,
) -> Option<(f32, f32, f32)> {
    let e1 = p1 - p0;
    let e2 = p2 - p0;
    let h = dir.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = orig - p0;
    let u = s.dot(h) * inv_det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = dir.dot(q) * inv_det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv_det;
    if t >= 0.0 && t <= t_max {
        Some((t, u, v))
    } else {
        None
    }
}

/// Exact 13-axis Akenine-Möller Triangle–AABB SAT intersection (UE `VoxelizeTri26`, `Cluster.cpp:1714`).
/// Eliminates the bloated empty-air AABB halo stamped around diagonal pine needles and twigs!
#[inline]
pub(in crate::dag_bvh) fn tri_intersects_box(
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    box_center: Vec3,
    half: f32,
) -> bool {
    let v0 = p0 - box_center;
    let v1 = p1 - box_center;
    let v2 = p2 - box_center;

    // 1. 3 Box face axes (AABB overlap)
    if separates(v0.x, v1.x, v2.x, half)
        || separates(v0.y, v1.y, v2.y, half)
        || separates(v0.z, v1.z, v2.z, half)
    {
        return false;
    }

    let e0 = v1 - v0;
    let e1 = v2 - v1;
    let e2 = v0 - v2;

    // 2. Triangle plane normal axis
    let n = e0.cross(e1);
    let r_n = half * (n.x.abs() + n.y.abs() + n.z.abs());
    let d_n = n.dot(v0);
    if d_n > r_n || d_n < -r_n {
        return false;
    }

    // 3. 9 edge × coordinate-axis separating tests
    for e in [e0, e1, e2] {
        let ex = e.x.abs();
        let ey = e.y.abs();
        let ez = e.z.abs();

        // e × X = (0, -e.z, e.y)
        if separates(
            -e.z * v0.y + e.y * v0.z,
            -e.z * v1.y + e.y * v1.z,
            -e.z * v2.y + e.y * v2.z,
            half * (ez + ey),
        ) {
            return false;
        }

        // e × Y = (e.z, 0, -e.x)
        if separates(
            e.z * v0.x - e.x * v0.z,
            e.z * v1.x - e.x * v1.z,
            e.z * v2.x - e.x * v2.z,
            half * (ez + ex),
        ) {
            return false;
        }

        // e × Z = (-e.y, e.x, 0)
        if separates(
            -e.y * v0.x + e.x * v0.y,
            -e.y * v1.x + e.x * v1.y,
            -e.y * v2.x + e.x * v2.y,
            half * (ey + ex),
        ) {
            return false;
        }
    }

    true
}

#[inline]
pub(in crate::dag_bvh) fn inverse_direction(dir: Vec3) -> Vec3 {
    dir.map(|d| {
        if d.abs() > 1e-7 {
            d.recip()
        } else {
            1e7_f32.copysign(d)
        }
    })
}
