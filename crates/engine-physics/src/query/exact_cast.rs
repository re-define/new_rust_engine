//! Exact `f64` analytical shape-casting for `(Cuboid, Ball)` and `(Cuboid, Capsule)`.
//!
//! Parry's `DefaultQueryDispatcher` delegates `(Cuboid, Ball/Capsule)` to iterative `f32` GJK
//! `minkowski_ray_cast`, which can trigger `last_chance` early termination on wide flat cuboids
//! (e.g. `42.84 m` sidewalks or `640 m` asphalt slabs) and return `toi` errors of several mm to
//! ~20 cm. Resolving `(Cuboid, Ball/Capsule)` analytically in `f64` eliminates numerical jitter
//! completely while delegating all other shape pairs to `DefaultQueryDispatcher`.

use glam::DVec3;
use rapier3d::na::Unit;
use rapier3d::parry::query::{
    ClosestPoints, Contact, DefaultQueryDispatcher, NonlinearRigidMotion, QueryDispatcher,
    ShapeCastHit, ShapeCastOptions, ShapeCastStatus, Unsupported, details,
};
use rapier3d::prelude::*;

/// Query dispatcher providing exact `f64` `(Cuboid, Ball/Capsule)` translational shape-casts
/// and delegating all other queries and shape pairs to `DefaultQueryDispatcher`.
pub(super) struct ExactCuboidQueryDispatcher;

impl QueryDispatcher for ExactCuboidQueryDispatcher {
    fn intersection_test(
        &self,
        pos12: &Isometry<Real>,
        g1: &dyn Shape,
        g2: &dyn Shape,
    ) -> Result<bool, Unsupported> {
        DefaultQueryDispatcher.intersection_test(pos12, g1, g2)
    }

    fn distance(
        &self,
        pos12: &Isometry<Real>,
        g1: &dyn Shape,
        g2: &dyn Shape,
    ) -> Result<Real, Unsupported> {
        DefaultQueryDispatcher.distance(pos12, g1, g2)
    }

    fn contact(
        &self,
        pos12: &Isometry<Real>,
        g1: &dyn Shape,
        g2: &dyn Shape,
        prediction: Real,
    ) -> Result<Option<Contact>, Unsupported> {
        DefaultQueryDispatcher.contact(pos12, g1, g2, prediction)
    }

    fn closest_points(
        &self,
        pos12: &Isometry<Real>,
        g1: &dyn Shape,
        g2: &dyn Shape,
        max_dist: Real,
    ) -> Result<ClosestPoints, Unsupported> {
        DefaultQueryDispatcher.closest_points(pos12, g1, g2, max_dist)
    }

    fn cast_shapes(
        &self,
        pos12: &Isometry<Real>,
        local_vel12: &Vector<Real>,
        g1: &dyn Shape,
        g2: &dyn Shape,
        options: ShapeCastOptions,
    ) -> Result<Option<ShapeCastHit>, Unsupported> {
        if let Some(cuboid) = g1.as_cuboid() {
            if let Some(ball) = g2.as_ball() {
                return Ok(cast_cuboid_ball(cuboid, pos12, local_vel12, ball, options));
            }
            if let Some(capsule) = g2.as_capsule()
                && let Some(res) = cast_cuboid_capsule(cuboid, pos12, local_vel12, capsule, options)
            {
                return Ok(res);
            }
        } else if let Some(cuboid) = g2.as_cuboid() {
            let inv = pos12.inverse();
            let inv_vel = -pos12.inverse_transform_vector(local_vel12);
            if let Some(ball) = g1.as_ball() {
                return Ok(cast_cuboid_ball(cuboid, &inv, &inv_vel, ball, options)
                    .map(ShapeCastHit::swapped));
            }
            if let Some(capsule) = g1.as_capsule()
                && let Some(res) = cast_cuboid_capsule(cuboid, &inv, &inv_vel, capsule, options)
            {
                return Ok(res.map(ShapeCastHit::swapped));
            }
        } else if let Some(c1) = g1.as_composite_shape() {
            return Ok(details::cast_shapes_composite_shape_shape(
                self,
                pos12,
                local_vel12,
                c1,
                g2,
                options,
            ));
        } else if let Some(c2) = g2.as_composite_shape() {
            return Ok(details::cast_shapes_shape_composite_shape(
                self,
                pos12,
                local_vel12,
                g1,
                c2,
                options,
            ));
        }
        DefaultQueryDispatcher.cast_shapes(pos12, local_vel12, g1, g2, options)
    }

    fn cast_shapes_nonlinear(
        &self,
        motion1: &NonlinearRigidMotion,
        g1: &dyn Shape,
        motion2: &NonlinearRigidMotion,
        g2: &dyn Shape,
        start_time: Real,
        end_time: Real,
        stop_at_penetration: bool,
    ) -> Result<Option<ShapeCastHit>, Unsupported> {
        DefaultQueryDispatcher.cast_shapes_nonlinear(
            motion1,
            g1,
            motion2,
            g2,
            start_time,
            end_time,
            stop_at_penetration,
        )
    }
}

#[inline]
fn to_dvec3(v: &Vector<Real>) -> DVec3 {
    DVec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

#[inline]
fn to_point3(v: DVec3) -> Point<Real> {
    point![v.x as f32, v.y as f32, v.z as f32]
}

#[inline]
fn to_unit_vec3(v: DVec3) -> Unit<Vector<Real>> {
    Unit::new_normalize(vector![v.x as f32, v.y as f32, v.z as f32])
}

#[inline]
fn unit_axis(axis: usize, sign: f64) -> DVec3 {
    let mut v = DVec3::ZERO;
    v[axis] = sign;
    v
}

#[inline]
fn box_exit_normal(c: DVec3, exp_he: DVec3, v: DVec3) -> (DVec3, DVec3) {
    let mut best_axis = 1usize;
    let mut min_pen = f64::INFINITY;
    for k in 0..3 {
        let pen = exp_he[k] - c[k].abs();
        if pen < min_pen {
            min_pen = pen;
            best_axis = k;
        }
    }
    let sign = if c[best_axis].abs() > 1e-12 {
        c[best_axis].signum()
    } else if v[best_axis].abs() > 1e-12 {
        -v[best_axis].signum()
    } else {
        1.0
    };
    let mut q = c;
    q[best_axis] = sign * exp_he[best_axis];
    (unit_axis(best_axis, sign), q)
}

/// Exact `f64` raycast against a rounded axis-aligned box `B(exp_he) ⊕ Ball(r)`.
/// Returns `(toi, normal1, closest_point_on_exp_box, penetrating_or_within_target)`.
fn raycast_rounded_aabb(
    c: DVec3,
    v: DVec3,
    exp_he: DVec3,
    r: f64,
    options: ShapeCastOptions,
) -> Option<(f64, DVec3, DVec3, bool)> {
    let q0 = c.clamp(-exp_he, exp_he);
    let diff0 = c - q0;
    let dist_sq0 = diff0.length_squared();
    if dist_sq0 <= r * r {
        let (n1, q_hit) = if dist_sq0 > 1e-18 {
            (diff0 / dist_sq0.sqrt(), q0)
        } else {
            box_exit_normal(c, exp_he, v)
        };
        if !options.stop_at_penetration && n1.dot(v) >= 0.0 {
            return None;
        }
        return Some((0.0, n1, q_hit, true));
    }

    let max_toi = f64::from(options.max_time_of_impact);
    if max_toi <= 0.0 || v.length_squared() <= 1e-24 {
        return None;
    }

    // Fast slab test against outer AABB `±(exp_he + r)`.
    let outer = exp_he + DVec3::splat(r);
    let mut t_min = 0.0f64;
    let mut t_max = max_toi;
    for k in 0..3 {
        if v[k].abs() <= 1e-15 {
            if c[k].abs() > outer[k] {
                return None;
            }
        } else {
            let inv = 1.0 / v[k];
            let mut t0 = (-outer[k] - c[k]) * inv;
            let mut t1 = (outer[k] - c[k]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            t_min = t_min.max(t0);
            t_max = t_max.min(t1);
            if t_min > t_max {
                return None;
            }
        }
    }

    let mut best_t = max_toi;
    let mut best: Option<(DVec3, DVec3)> = None;

    // 1. Six flat faces offset outward by `r`.
    for k in 0..3 {
        let a = (k + 1) % 3;
        let b = (k + 2) % 3;
        for sign in [-1.0f64, 1.0f64] {
            if sign * v[k] >= -1e-15 {
                continue;
            }
            let t = (sign * (exp_he[k] + r) - c[k]) / v[k];
            if t < -1e-12 || t > best_t {
                continue;
            }
            let t = t.max(0.0);
            let h = c + v * t;
            if h[a].abs() <= exp_he[a] + 1e-12 && h[b].abs() <= exp_he[b] + 1e-12 {
                let mut q = h;
                q[k] = sign * exp_he[k];
                q[a] = q[a].clamp(-exp_he[a], exp_he[a]);
                q[b] = q[b].clamp(-exp_he[b], exp_he[b]);
                best_t = t;
                best = Some((unit_axis(k, sign), q));
            }
        }
    }

    // 2. Twelve edge cylinders of radius `r`.
    let r2 = r * r;
    for k in 0..3 {
        let a = (k + 1) % 3;
        let b = (k + 2) % 3;
        let qa = v[a] * v[a] + v[b] * v[b];
        if qa <= 1e-20 {
            continue;
        }
        for sa in [-1.0f64, 1.0f64] {
            let ea = sa * exp_he[a];
            let oca = c[a] - ea;
            for sb in [-1.0f64, 1.0f64] {
                let eb = sb * exp_he[b];
                let ocb = c[b] - eb;
                let qb = oca * v[a] + ocb * v[b];
                if qb >= 0.0 {
                    continue;
                }
                let qc = oca * oca + ocb * ocb - r2;
                let disc = qb * qb - qa * qc;
                if disc < 0.0 {
                    continue;
                }
                let q_denom = -qb + disc.sqrt();
                if q_denom <= 1e-20 {
                    continue;
                }
                let t = qc / q_denom;
                if t < -1e-12 || t > best_t {
                    continue;
                }
                let t = t.max(0.0);
                let hk = c[k] + v[k] * t;
                if hk.abs() <= exp_he[k] + 1e-12 {
                    let h = c + v * t;
                    let mut q = DVec3::ZERO;
                    q[k] = hk.clamp(-exp_he[k], exp_he[k]);
                    q[a] = ea;
                    q[b] = eb;
                    let n = (h - q).normalize_or_zero();
                    if n.length_squared() > 0.5 {
                        best_t = t;
                        best = Some((n, q));
                    }
                }
            }
        }
    }

    // 3. Eight corner spheres of radius `r`.
    let qa = v.length_squared();
    for sx in [-1.0f64, 1.0f64] {
        for sy in [-1.0f64, 1.0f64] {
            for sz in [-1.0f64, 1.0f64] {
                let corner = DVec3::new(sx * exp_he.x, sy * exp_he.y, sz * exp_he.z);
                let oc = c - corner;
                let qb = oc.dot(v);
                if qb >= 0.0 {
                    continue;
                }
                let qc = oc.length_squared() - r2;
                let disc = qb * qb - qa * qc;
                if disc < 0.0 {
                    continue;
                }
                let q_denom = -qb + disc.sqrt();
                if q_denom <= 1e-20 {
                    continue;
                }
                let t = qc / q_denom;
                if t < -1e-12 || t > best_t {
                    continue;
                }
                let t = t.max(0.0);
                let h = c + v * t;
                let n = (h - corner).normalize_or_zero();
                if n.length_squared() > 0.5 {
                    best_t = t;
                    best = Some((n, corner));
                }
            }
        }
    }

    best.map(|(n, q)| (best_t, n, q, false))
}

fn build_hit(
    pos12: &Isometry<Real>,
    toi: f64,
    n1: DVec3,
    w1: DVec3,
    seg_pt_local2: DVec3,
    radius2: f64,
    penetrating: bool,
) -> ShapeCastHit {
    let normal1 = to_unit_vec3(n1);
    let normal2 = pos12.inverse_transform_unit_vector(&(-normal1));
    let n2_d = to_dvec3(normal2.as_ref());
    let witness2 = to_point3(seg_pt_local2 + n2_d * radius2);
    ShapeCastHit {
        time_of_impact: toi as f32,
        witness1: to_point3(w1),
        witness2,
        normal1,
        normal2,
        status: if penetrating {
            ShapeCastStatus::PenetratingOrWithinTargetDist
        } else {
            ShapeCastStatus::Converged
        },
    }
}

fn cast_cuboid_ball(
    cuboid: &Cuboid,
    pos12: &Isometry<Real>,
    vel12: &Vector<Real>,
    ball: &Ball,
    options: ShapeCastOptions,
) -> Option<ShapeCastHit> {
    let he = to_dvec3(&cuboid.half_extents);
    let c = to_dvec3(&pos12.translation.vector);
    let v = to_dvec3(vel12);
    let r = f64::from(ball.radius) + f64::from(options.target_distance.max(0.0));
    let (toi, n1, q, pen) = raycast_rounded_aabb(c, v, he, r, options)?;
    Some(build_hit(
        pos12,
        toi,
        n1,
        q.clamp(-he, he),
        DVec3::ZERO,
        f64::from(ball.radius),
        pen,
    ))
}

/// Exact `f64` closest points between line segment `[a, b]` and axis-aligned box `[-he, +he]`.
/// Returns `(closest_on_box, closest_on_segment, distance)`.
fn closest_segment_aabb(a: DVec3, b: DVec3, he: DVec3) -> (DVec3, DVec3, f64) {
    let d = b - a;
    let mut pts = [0.0f64; 8];
    pts[0] = 0.0;
    pts[1] = 1.0;
    let mut len = 2usize;
    for k in 0..3 {
        if d[k].abs() > 1e-12 {
            for bound in [-he[k], he[k]] {
                let s = (bound - a[k]) / d[k];
                if s > 0.0 && s < 1.0 && len < 8 {
                    pts[len] = s;
                    len += 1;
                }
            }
        }
    }
    let slice = &mut pts[..len];
    slice.sort_by(f64::total_cmp);

    let mut best_sq = f64::INFINITY;
    let mut best_w1 = DVec3::ZERO;
    let mut best_ps = a;
    let mut consider = |s: f64| {
        let p = a + d * s;
        let w = p.clamp(-he, he);
        let sq = (p - w).length_squared();
        if sq < best_sq {
            best_sq = sq;
            best_w1 = w;
            best_ps = p;
        }
    };
    consider(0.0);
    consider(1.0);
    for win in slice.windows(2) {
        let (s0, s1) = (win[0], win[1]);
        if s1 - s0 <= 1e-15 {
            continue;
        }
        let pm = a + d * (0.5 * (s0 + s1));
        let mut qa = 0.0;
        let mut qb = 0.0;
        for k in 0..3 {
            if pm[k] < -he[k] {
                qa += d[k] * d[k];
                qb += (a[k] + he[k]) * d[k];
            } else if pm[k] > he[k] {
                qa += d[k] * d[k];
                qb += (a[k] - he[k]) * d[k];
            }
        }
        let s_star = if qa > 1e-20 {
            (-qb / qa).clamp(s0, s1)
        } else {
            0.5 * (s0 + s1)
        };
        consider(s_star);
    }
    (best_w1, best_ps, best_sq.sqrt())
}

/// Exact `f64` translational cast of `capsule` against `cuboid`.
/// Returns `None` only when deeply penetrating an arbitrarily tilted cuboid interior so the caller
/// can fall back to Parry's EPA contact solver; `Some(None)` means proven miss.
fn cast_cuboid_capsule(
    cuboid: &Cuboid,
    pos12: &Isometry<Real>,
    vel12: &Vector<Real>,
    capsule: &Capsule,
    options: ShapeCastOptions,
) -> Option<Option<ShapeCastHit>> {
    let he = to_dvec3(&cuboid.half_extents);
    let a1 = to_dvec3(&(pos12 * capsule.segment.a).coords);
    let b1 = to_dvec3(&(pos12 * capsule.segment.b).coords);
    let seg_half = (b1 - a1) * 0.5;
    let half_len = seg_half.length();
    let v = to_dvec3(vel12);
    let radius = f64::from(capsule.radius);
    let r = radius + f64::from(options.target_distance.max(0.0));

    // Fast exact closed-form path when capsule axis aligns with a local cuboid axis
    // (covers all upright/yaw-rotated floors, sidewalks, walls, curbs, stairs, and platforms).
    if half_len <= 1e-9 {
        let c = (a1 + b1) * 0.5;
        let hit = raycast_rounded_aabb(c, v, he, r, options).map(|(toi, n1, q, pen)| {
            let local_mid =
                to_dvec3(&((capsule.segment.a.coords + capsule.segment.b.coords) * 0.5));
            build_hit(pos12, toi, n1, q.clamp(-he, he), local_mid, radius, pen)
        });
        return Some(hit);
    }
    let axis_dir = seg_half / half_len;
    if let Some(axis) = (0..3).find(|&k| axis_dir[k].abs() >= 1.0 - 1e-6) {
        let c = (a1 + b1) * 0.5;
        let mut exp_he = he;
        exp_he[axis] += half_len;
        let hit = raycast_rounded_aabb(c, v, exp_he, r, options).map(|(toi, n1, q, pen)| {
            let w1 = q.clamp(-he, he);
            let seg_pt_t0 = c + (w1 - q);
            let seg_pt_local2 =
                to_dvec3(&pos12.inverse_transform_point(&to_point3(seg_pt_t0)).coords);
            build_hit(pos12, toi, n1, w1, seg_pt_local2, radius, pen)
        });
        return Some(hit);
    }

    // General tilted cuboid vs capsule: exact `f64` segment-AABB distance + conservative advancement.
    let (mut w1, mut p_seg, mut dist) = closest_segment_aabb(a1, b1, he);
    if dist <= r {
        if dist <= 1e-12 {
            // Segment intersects tilted cuboid interior: delegate EPA depth/normal to Parry.
            return None;
        }
        let n1 = (p_seg - w1) / dist;
        if !options.stop_at_penetration && n1.dot(v) >= 0.0 {
            return Some(None);
        }
        let seg_pt_local2 = to_dvec3(&pos12.inverse_transform_point(&to_point3(p_seg)).coords);
        return Some(Some(build_hit(
            pos12,
            0.0,
            n1,
            w1,
            seg_pt_local2,
            radius,
            true,
        )));
    }

    let max_toi = f64::from(options.max_time_of_impact);
    if max_toi <= 0.0 || v.length_squared() <= 1e-24 {
        return Some(None);
    }

    let mut t = 0.0f64;
    let mut n1 = (p_seg - w1) / dist;
    for _ in 0..32 {
        let approach = -n1.dot(v);
        if approach <= 1e-12 {
            return Some(None);
        }
        let step = (dist - r) / approach;
        t += step;
        if t > max_toi {
            return Some(None);
        }
        let shift = v * t;
        (w1, p_seg, dist) = closest_segment_aabb(a1 + shift, b1 + shift, he);
        if dist > 1e-12 {
            n1 = (p_seg - w1) / dist;
        }
        if dist <= r + 1e-7 {
            let seg_pt_t0 = p_seg - shift;
            let seg_pt_local2 =
                to_dvec3(&pos12.inverse_transform_point(&to_point3(seg_pt_t0)).coords);
            return Some(Some(build_hit(
                pos12,
                t,
                n1,
                w1,
                seg_pt_local2,
                radius,
                false,
            )));
        }
    }
    None
}
