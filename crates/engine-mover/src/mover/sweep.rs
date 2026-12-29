//! Capsule sweep-and-slide, step-up climbing, depenetration, and walkable floor support resolution.

use super::{
    CAPSULE_SWEEP_HOVER_M, FLOOR_EDGE_REJECT_M, MoverComponent, SHAPE_CAST_TARGET_DIST_M,
    WALKABLE_FLOOR_NORMAL_Y,
};
use crate::modes::ModeId;
use engine_core::EntityId;
use engine_physics::{BodyKind, PhysicsSceneQuery};
use glam::{DVec3, Vec3};

/// Verify whether a capsule-hemisphere contact `hit` lies on a walkable surface or step tread edge.
/// When a rounded capsule bottom contacts a sharp horizontal step edge at offset `d`, the capsule's
/// radial normal has `normal.y = sqrt(R^2 - d^2) / R < WALKABLE_FLOOR_NORMAL_Y` even though the
/// step's top tread face is completely flat (`face_normal = +Y`). Probing `1.5 cm` inward across
/// the contacted edge distinguishes real walkable stair/curb treads from steep unwalkable wedges
/// and thin vertical barriers.
fn probe_walkable_tread(
    q: &dyn PhysicsSceneQuery,
    capsule_center: DVec3,
    hit: &engine_physics::SweepHit,
    fallback_horiz_dir: Vec3,
    ignore: EntityId,
) -> Option<engine_physics::SweepHit> {
    if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
        return Some(*hit);
    }
    // Fast-path: true collider face normal (e.g., flat cuboid stair tread edge) avoids an extra raycast.
    if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
        let mut resolved = *hit;
        resolved.normal = hit.surface_normal;
        return Some(resolved);
    }
    if hit.normal.y <= 0.08 {
        return None;
    }
    let to_edge = Vec3::new(
        (hit.point.x - capsule_center.x) as f32,
        0.0,
        (hit.point.z - capsule_center.z) as f32,
    );
    let dir = to_edge
        .try_normalize()
        .or_else(|| fallback_horiz_dir.with_y(0.0).try_normalize())?;
    let probe_origin =
        hit.point + DVec3::new(f64::from(dir.x) * 0.015, 0.025, f64::from(dir.z) * 0.015);
    let tread = q.raycast_down(probe_origin, 0.06, Some(ignore))?;
    (tread.normal.y >= WALKABLE_FLOOR_NORMAL_Y && (tread.point.y - hit.point.y).abs() <= 0.03)
        .then_some(tread)
}
impl MoverComponent {
    pub(super) fn sweep_and_slide(
        &mut self,
        initial_delta: Vec3,
        query: Option<&dyn PhysicsSceneQuery>,
        traversing: bool,
        was_grounded: bool,
        dt: f32,
    ) -> (Vec3, Vec3, Option<f32>) {
        let Some(q) = query else {
            return (initial_delta, initial_delta, None);
        };
        let hh = self.current_half_height();
        let rad = self.capsule_radius;
        let hover_offset = f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M);
        let mut origin = self.state.position + DVec3::Y * hover_offset;
        let mut remaining = initial_delta;
        let mut total_delta = Vec3::ZERO;
        let mut relevant_delta = Vec3::ZERO;
        let mut landing_toi: Option<f32> = None;

        for iter in 0..4 {
            if remaining.length_squared() < 1e-10 {
                break;
            }
            let Some(hit) = q.sweep_capsule(origin, hh, rad, remaining, Some(self.entity)) else {
                total_delta += remaining;
                relevant_delta += remaining;
                break;
            };
            let safe = if !hit.started_penetrating && hit.toi > 0.0 {
                remaining * (hit.toi - 0.001 / remaining.length()).clamp(0.0, 1.0)
            } else {
                Vec3::ZERO
            };

            // Optional ChaosMover-inspired horizontal push reaction impulse on dynamic bodies.
            if self.ground_reaction.enabled
                && !traversing
                && let Some(hit_entity) = hit.hit_entity
                && q.body_kind(hit_entity) == Some(BodyKind::Dynamic)
            {
                let push_dir = (-hit.normal).with_y(0.).normalize_or_zero();
                let approach_speed = (remaining / dt.max(1e-4)).dot(push_dir).max(0.0);
                if approach_speed > 0.05 && push_dir.length_squared() > 0.25 {
                    let desired_force =
                        self.ground_reaction.character_mass_kg * (approach_speed / dt.max(1e-4));
                    let clamped_force = desired_force.min(self.ground_reaction.radial_force_limit);
                    self.push_reaction(hit_entity, push_dir * (clamped_force * dt));
                }
            }

            // Airborne walkable landing mid-step: stop vertical descent cleanly and report `toi`
            // so `integrate` can refund `remaining_dt * (1.0 - toi)` into `WalkingMode`.
            if !was_grounded
                && !traversing
                && iter == 0
                && remaining.y < -1e-4
                && hit.toi > 0.05
                && hit.toi < 0.95
                && (hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y
                    || hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y)
            {
                total_delta += safe;
                relevant_delta += safe;
                landing_toi = Some(hit.toi);
                break;
            }

            // 1. Walkable ramp deflection (`UGroundMovementUtils::ComputeDeflectedMoveOntoRamp`):
            // preserve horizontal direction projected onto the walkable ramp plane.
            let ramp_normal = if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
                Some(hit.normal)
            } else if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
                Some(hit.surface_normal)
            } else {
                None
            };
            if was_grounded
                && !traversing
                && !hit.started_penetrating
                && hit.toi > 0.0
                && let Some(rn) = ramp_normal
            {
                total_delta += safe;
                relevant_delta += safe;
                origin += safe.as_dvec3();
                let rem = remaining - safe;
                let rem_h = rem.with_y(0.0);
                if rem_h.length_squared() > 1e-10 {
                    let ramp_y = -(rn.x * rem_h.x + rn.z * rem_h.z) / rn.y;
                    let mut deflected = Vec3::new(rem_h.x, ramp_y, rem_h.z);
                    if self.max_step_height > 0.01 && deflected.y > self.max_step_height {
                        deflected *= self.max_step_height / deflected.y;
                    }
                    remaining = deflected;
                    continue;
                }
                break;
            }

            // 2. Grounded auto step-up (`UGroundMovementUtils::TryMoveToStepUp`):
            // handles both vertical risers and rounded lower-hemisphere contacts on low curbs/stairs
            // where `0 < hit.normal.y < WALKABLE_FLOOR_NORMAL_Y` (or `hit.toi == 0.0`).
            let current_feet_y = origin.y - hover_offset;
            let upper_cyl_top_y = current_feet_y + f64::from(rad + 2.0 * hh);
            if was_grounded
                && !traversing
                && self.max_step_height > 0.01
                && hit.point.y > current_feet_y + 0.002
                && hit.point.y <= upper_cyl_top_y
            {
                let step_origin = origin + safe.as_dvec3();
                let rem_after_safe = remaining - safe;
                let horiz = rem_after_safe.with_y(0.0);
                if horiz.length_squared() > 1e-10 {
                    let max_step = self.max_step_height;
                    let lift = q
                        .sweep_capsule(step_origin, hh, rad, Vec3::Y * max_step, Some(self.entity))
                        .map_or(max_step, |up| (max_step * up.toi - 0.002).max(0.0));
                    if lift > 0.015 {
                        let lifted_origin = step_origin + DVec3::Y * f64::from(lift);
                        let mut step_fwd =
                            match q.sweep_capsule(lifted_origin, hh, rad, horiz, Some(self.entity))
                            {
                                None => horiz,
                                Some(fwd_hit) => {
                                    let first = if fwd_hit.toi > 0.0 {
                                        horiz
                                            * (fwd_hit.toi - 0.001 / horiz.length()).clamp(0.0, 1.0)
                                    } else {
                                        Vec3::ZERO
                                    };
                                    // Lifted lateral wall-slide (`GroundMovementUtils.cpp:200`) so diagonal
                                    // stair climbing along a handrail or side wall still advances up the stairs.
                                    let rem_fwd = horiz - first;
                                    let wall_n = fwd_hit.normal.with_y(0.0).normalize_or_zero();
                                    let slide_h = if wall_n.length_squared() > 0.25 {
                                        let inward = rem_fwd.dot(wall_n);
                                        if inward < 0.0 {
                                            rem_fwd - wall_n * inward
                                        } else {
                                            Vec3::ZERO
                                        }
                                    } else {
                                        Vec3::ZERO
                                    };
                                    if slide_h.length_squared() > 1e-10 && slide_h.dot(horiz) > 0.0
                                    {
                                        let mid = lifted_origin + first.as_dvec3();
                                        let second = q
                                            .sweep_capsule(mid, hh, rad, slide_h, Some(self.entity))
                                            .map_or(slide_h, |h2| {
                                                if h2.toi > 0.0 {
                                                    slide_h
                                                        * (h2.toi - 0.001 / slide_h.length())
                                                            .clamp(0.0, 1.0)
                                                } else {
                                                    Vec3::ZERO
                                                }
                                            });
                                        first + second
                                    } else {
                                        first
                                    }
                                }
                            };
                        if step_fwd.length_squared() > 1e-8 {
                            let settled_top = lifted_origin + step_fwd.as_dvec3();
                            let drop_dist = lift + CAPSULE_SWEEP_HOVER_M + 0.02;
                            if let Some(down) = q.sweep_capsule(
                                settled_top,
                                hh,
                                rad,
                                -Vec3::Y * drop_dist,
                                Some(self.entity),
                            ) && let Some(tread) =
                                probe_walkable_tread(q, settled_top, &down, step_fwd, self.entity)
                            {
                                let tread_step = (tread.point.y - current_feet_y) as f32;
                                let center_bot_y = (settled_top.y - f64::from(hh))
                                    - f64::from(drop_dist * down.toi);
                                let new_feet_y =
                                    center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M);
                                let rise = (new_feet_y - current_feet_y) as f32;
                                if tread_step <= max_step + 0.015
                                    && rise >= -0.01
                                    && rise <= max_step + 0.01
                                {
                                    step_fwd.y = 0.0;
                                    let step_total =
                                        safe + Vec3::new(step_fwd.x, rise.max(0.0), step_fwd.z);
                                    let step_relevant = safe + step_fwd;
                                    total_delta += step_total;
                                    relevant_delta += step_relevant;
                                    origin += step_total.as_dvec3();
                                    remaining = Vec3::new(
                                        rem_after_safe.x - step_fwd.x,
                                        rem_after_safe.y.max(0.0),
                                        rem_after_safe.z - step_fwd.z,
                                    );
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            // 3. Surface slide (`UGroundMovementUtils::TryWalkToSlideAlongSurface`):
            // never push a grounded walker upward along an unwalkable barrier that rejected StepUp.
            total_delta += safe;
            relevant_delta += safe;
            origin += safe.as_dvec3();
            remaining -= safe;

            let slide_normal = if was_grounded
                && !traversing
                && hit.normal.y > 0.0
                && hit.normal.y < WALKABLE_FLOOR_NORMAL_Y
            {
                hit.normal.with_y(0.0).try_normalize().unwrap_or(hit.normal)
            } else {
                hit.normal
            };

            let inward = remaining.dot(slide_normal);
            if inward >= -1e-6 || hit.started_penetrating {
                // Resting inside the shape-cast `target_distance` skin (`5 mm`) or embedded:
                // nudge both `origin` and `total_delta` clear so subsequent frames never trap.
                let nudge_dist = if hit.started_penetrating || safe.length_squared() < 1e-12 {
                    SHAPE_CAST_TARGET_DIST_M + 0.0005
                } else {
                    0.001
                };
                let nudge = slide_normal * nudge_dist;
                origin += nudge.as_dvec3();
                total_delta += nudge;
                if inward < -1e-6 {
                    remaining -= slide_normal * inward;
                }
                continue;
            }
            remaining -= slide_normal * inward;
            if traversing && hit.normal.y < WALKABLE_FLOOR_NORMAL_Y {
                self.cancel_traversal();
                break;
            }
        }
        (total_delta, relevant_delta, landing_toi)
    }

    /// UE6-modeled (`UFloorQueryUtils::FindFloor` + `TryMoveToAdjustHeightAboveFloor`) capsule
    /// floor sweep with adjacent-wall edge rejection and perch radius validation.
    pub(super) fn resolve_ground_support(
        &mut self,
        query: Option<&dyn PhysicsSceneQuery>,
        proposed_vy: f32,
        dt: f32,
        was_grounded: bool,
    ) {
        self.state.grounded = false;
        self.state.support = None;
        let can_snap = proposed_vy <= 0.01
            && self
                .state
                .traversal
                .is_none_or(|path| self.state.mode_time + dt >= path.duration_s);
        if let Some(q) = query {
            let down = if was_grounded {
                self.max_step_height.max(0.22) + 0.02
            } else {
                0.04
            };
            if can_snap {
                let hh = self.current_half_height();
                let rad = self.capsule_radius;
                let origin =
                    self.state.position + DVec3::Y * f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M);
                let sweep_dist = down + CAPSULE_SWEEP_HOVER_M + SHAPE_CAST_TARGET_DIST_M;
                let perch_rad = (rad * 0.60).clamp(0.08, rad);

                let mut resolved_floor: Option<(f64, Vec3, Option<EntityId>)> = None;

                if let Some(full_hit) =
                    q.sweep_capsule(origin, hh, rad, -Vec3::Y * sweep_dist, Some(self.entity))
                {
                    if (full_hit.started_penetrating || full_hit.toi == 0.0)
                        && let Some(pop) = q.support(self.state.position, 0.20, 0.02, self.entity)
                        && pop.point.y > self.state.position.y
                    {
                        // Depenetrate upward if a rising floor or spawn embedded the feet slightly.
                        resolved_floor = Some((pop.point.y, pop.normal, pop.hit_entity));
                    } else if let Some(tread) =
                        probe_walkable_tread(q, origin, &full_hit, Vec3::ZERO, self.entity)
                    {
                        let center_bot_y =
                            (origin.y - f64::from(hh)) - f64::from(sweep_dist * full_hit.toi);
                        let floor_y = center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M);
                        let horiz_dist_sq = ((full_hit.point.x - origin.x).powi(2)
                            + (full_hit.point.z - origin.z).powi(2))
                            as f32;
                        let valid_perch = if horiz_dist_sq <= perch_rad * perch_rad {
                            true
                        } else {
                            // Contact is near the outer capsule rim: accept if an inner perch sweep
                            // confirms a lower stair tread/road within `max_step_height` (straddling
                            // a step), otherwise reject so characters cleanly fall off tall cliffs.
                            let perch_dist =
                                self.max_step_height.max(0.22) + 0.08 + CAPSULE_SWEEP_HOVER_M;
                            q.sweep_capsule(
                                origin,
                                hh,
                                perch_rad,
                                -Vec3::Y * perch_dist,
                                Some(self.entity),
                            )
                            .and_then(|ph| {
                                probe_walkable_tread(q, origin, &ph, Vec3::ZERO, self.entity)
                            })
                            .is_some()
                        };
                        if valid_perch {
                            resolved_floor = Some((
                                floor_y,
                                tread.normal,
                                tread.hit_entity.or(full_hit.hit_entity),
                            ));
                        }
                    } else {
                        // Full-radius sweep grazed an adjacent vertical wall or unwalkable obstacle:
                        // retry with a slightly narrower capsule (`SWEEP_EDGE_REJECT_DISTANCE`).
                        let inner_rad = (rad - FLOOR_EDGE_REJECT_M).max(0.08);
                        if inner_rad < rad
                            && let Some(inner_hit) = q.sweep_capsule(
                                origin,
                                hh,
                                inner_rad,
                                -Vec3::Y * sweep_dist,
                                Some(self.entity),
                            )
                            && let Some(tread) =
                                probe_walkable_tread(q, origin, &inner_hit, Vec3::ZERO, self.entity)
                        {
                            let inner_bot_y =
                                (origin.y - f64::from(hh)) - f64::from(sweep_dist * inner_hit.toi);
                            let floor_y =
                                inner_bot_y - f64::from(inner_rad + SHAPE_CAST_TARGET_DIST_M);
                            resolved_floor = Some((
                                floor_y,
                                tread.normal,
                                tread.hit_entity.or(inner_hit.hit_entity),
                            ));
                        }
                    }
                }

                if let Some((floor_y, normal, support_entity)) = resolved_floor {
                    self.state.position.y = floor_y;
                    self.state.grounded = true;
                    self.state.ground_normal = normal;
                    self.state.support = support_entity;
                    // Optional ChaosMover-inspired downward gravitational reaction on dynamic floors.
                    if self.ground_reaction.enabled
                        && let Some(sup) = support_entity
                        && q.body_kind(sup) == Some(BodyKind::Dynamic)
                    {
                        let weight = self.ground_reaction.character_mass_kg
                            * self.falling.gravity.abs()
                            * self
                                .ground_reaction
                                .fractional_ground_reaction
                                .clamp(0.0, 1.0);
                        let impulse = (-normal * (weight * dt))
                            .clamp_length_max(self.ground_reaction.radial_force_limit * dt);
                        self.push_reaction(sup, impulse);
                    }
                    if let Some(kick) = support_entity.and_then(|e| q.surface_impulse(e))
                        && kick.y > 0.
                    {
                        self.state.velocity.y = 0.;
                        self.state.velocity += kick;
                        self.state.support = None;
                        self.state.grounded = false;
                        self.blackboard.relative_base = None;
                        self.enter_mode(ModeId::FALLING);
                        self.state.jumps = 1;
                        self.events.jump = 1;
                    }
                }
            }
        } else if can_snap && self.state.position.y <= 0. {
            self.state.position.y = 0.;
            self.state.grounded = true;
            self.state.ground_normal = Vec3::Y;
        }
        if self.state.grounded {
            if !was_grounded {
                self.events.landed = true;
                self.events.landing_speed = (-proposed_vy).max(0.);
            }
            self.state.velocity.y = 0.;
            self.state.jumps = 0;
        }
    }
}
