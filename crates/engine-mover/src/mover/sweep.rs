//! Capsule sweep-and-slide, step-up climbing, depenetration, and walkable floor support resolution.

use super::{MoverComponent, WALKABLE_FLOOR_NORMAL_Y};
use crate::modes::ModeId;
use engine_core::EntityId;
use engine_physics::{BodyKind, PhysicsSceneQuery, SweepHit};
use glam::{DVec3, Vec3};

/// Vertical hover offset used when starting horizontal capsule sweeps above a walkable floor.
const CAPSULE_SWEEP_HOVER_M: f32 = 0.01;
/// Shape-cast target skin distance used by `QueryWorld::sweep_capsule_filtered`.
const SHAPE_CAST_TARGET_DIST_M: f32 = 0.005;
/// Radius reduction for adjacent-wall rejection during downward floor sweeps (`UFloorQueryUtils`).
const FLOOR_EDGE_REJECT_M: f32 = 0.04;

#[derive(Clone, Copy)]
struct SweepCapsule {
    hh: f32,
    rad: f32,
    hover_offset: f64,
}

struct StepUpOutcome {
    total: Vec3,
    relevant: Vec3,
    remaining: Vec3,
}

#[derive(Clone, Copy)]
struct FloorSupport {
    y: f64,
    normal: Vec3,
    entity: Option<EntityId>,
}

#[inline]
fn safe_sweep_delta(delta: Vec3, toi: f32) -> Vec3 {
    if toi > 0.0 {
        delta * (toi - 0.001 / delta.length()).clamp(0.0, 1.0)
    } else {
        Vec3::ZERO
    }
}

#[inline]
fn walkable_hit_normal(hit: &SweepHit) -> Option<Vec3> {
    if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
        Some(hit.normal)
    } else if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
        Some(hit.surface_normal)
    } else {
        None
    }
}

#[inline]
fn feet_y_from_down_sweep(origin_y: f64, hh: f32, rad: f32, sweep_dist: f32, toi: f32) -> f64 {
    let center_bot_y = (origin_y - f64::from(hh)) - f64::from(sweep_dist * toi);
    center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M)
}

/// Verify whether a capsule-hemisphere contact `hit` lies on a walkable surface or step tread edge.
/// When a rounded capsule bottom contacts a sharp horizontal step edge at offset `d`, the capsule's
/// radial normal has `normal.y = sqrt(R^2 - d^2) / R < WALKABLE_FLOOR_NORMAL_Y` even though the
/// step's top tread face is completely flat (`face_normal = +Y`). Probing `1.5 cm` inward across
/// the contacted edge distinguishes real walkable stair/curb treads from steep unwalkable wedges
/// and thin vertical barriers.
fn probe_walkable_tread(
    q: &dyn PhysicsSceneQuery,
    capsule_center: DVec3,
    hit: &SweepHit,
    fallback_horiz_dir: Vec3,
    ignore: EntityId,
) -> Option<SweepHit> {
    if let Some(normal) = walkable_hit_normal(hit) {
        let mut resolved = *hit;
        resolved.normal = normal;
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
        debug_assert!(dt >= 1e-4);
        let Some(q) = query else {
            return (initial_delta, initial_delta, None);
        };
        let hh = self.current_half_height();
        let rad = self.capsule_radius;
        let capsule = SweepCapsule {
            hh,
            rad,
            hover_offset: f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M),
        };
        let mut origin = self.state.position + DVec3::Y * capsule.hover_offset;
        let mut remaining = initial_delta;
        let mut total_delta = Vec3::ZERO;
        let mut relevant_delta = Vec3::ZERO;
        let mut landing_toi: Option<f32> = None;

        for iter in 0..4 {
            if remaining.length_squared() < 1e-10 {
                break;
            }
            let Some(hit) = q.sweep_capsule(
                origin,
                capsule.hh,
                capsule.rad,
                remaining,
                Some(self.entity),
            ) else {
                total_delta += remaining;
                relevant_delta += remaining;
                break;
            };
            let safe = if !hit.started_penetrating {
                safe_sweep_delta(remaining, hit.toi)
            } else {
                Vec3::ZERO
            };

            if self.ground_reaction.enabled && !traversing {
                self.emit_push_reaction(q, &hit, remaining, dt);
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
            if was_grounded
                && !traversing
                && !hit.started_penetrating
                && hit.toi > 0.0
                && let Some(rn) = walkable_hit_normal(&hit)
            {
                total_delta += safe;
                relevant_delta += safe;
                origin += safe.as_dvec3();
                let rem_h = (remaining - safe).with_y(0.0);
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
            let current_feet_y = origin.y - capsule.hover_offset;
            let upper_cyl_top_y = current_feet_y + f64::from(capsule.rad + 2.0 * capsule.hh);
            if was_grounded
                && !traversing
                && self.max_step_height > 0.01
                && hit.point.y > current_feet_y + 0.002
                && hit.point.y <= upper_cyl_top_y
                && let Some(step) = self.try_step_up(q, capsule, origin, safe, remaining - safe)
            {
                total_delta += step.total;
                relevant_delta += step.relevant;
                origin += step.total.as_dvec3();
                remaining = step.remaining;
                continue;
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

    /// Optional ChaosMover-inspired horizontal push reaction impulse on dynamic bodies.
    fn emit_push_reaction(
        &mut self,
        q: &dyn PhysicsSceneQuery,
        hit: &SweepHit,
        remaining: Vec3,
        dt: f32,
    ) {
        let Some(hit_entity) = hit.hit_entity else {
            return;
        };
        if q.body_kind(hit_entity) != Some(BodyKind::Dynamic) {
            return;
        }
        let push_dir = (-hit.normal).with_y(0.).normalize_or_zero();
        let approach_speed = (remaining / dt).dot(push_dir).max(0.0);
        if approach_speed > 0.05 && push_dir.length_squared() > 0.25 {
            let desired_force = self.ground_reaction.character_mass_kg * (approach_speed / dt);
            let clamped_force = desired_force.min(self.ground_reaction.radial_force_limit);
            self.push_reaction(hit_entity, push_dir * (clamped_force * dt));
        }
    }

    /// Advance horizontally while lifted during step-up, with lifted lateral wall-slide
    /// (`GroundMovementUtils.cpp:200`) so diagonal stair climbing along a handrail still advances.
    fn sweep_lifted_horizontal(
        &self,
        q: &dyn PhysicsSceneQuery,
        capsule: SweepCapsule,
        lifted_origin: DVec3,
        horiz: Vec3,
    ) -> Vec3 {
        let Some(fwd_hit) = q.sweep_capsule(
            lifted_origin,
            capsule.hh,
            capsule.rad,
            horiz,
            Some(self.entity),
        ) else {
            return horiz;
        };
        let first = safe_sweep_delta(horiz, fwd_hit.toi);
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
        if slide_h.length_squared() > 1e-10 && slide_h.dot(horiz) > 0.0 {
            let mid = lifted_origin + first.as_dvec3();
            let second = q
                .sweep_capsule(mid, capsule.hh, capsule.rad, slide_h, Some(self.entity))
                .map_or(slide_h, |h2| safe_sweep_delta(slide_h, h2.toi));
            first + second
        } else {
            first
        }
    }

    fn try_step_up(
        &self,
        q: &dyn PhysicsSceneQuery,
        capsule: SweepCapsule,
        origin: DVec3,
        safe: Vec3,
        rem_after_safe: Vec3,
    ) -> Option<StepUpOutcome> {
        let horiz = rem_after_safe.with_y(0.0);
        if horiz.length_squared() <= 1e-10 {
            return None;
        }
        let max_step = self.max_step_height;
        let step_origin = origin + safe.as_dvec3();
        let lift = q
            .sweep_capsule(
                step_origin,
                capsule.hh,
                capsule.rad,
                Vec3::Y * max_step,
                Some(self.entity),
            )
            .map_or(max_step, |up| (max_step * up.toi - 0.002).max(0.0));
        if lift <= 0.015 {
            return None;
        }
        let lifted_origin = step_origin + DVec3::Y * f64::from(lift);
        let mut step_fwd = self.sweep_lifted_horizontal(q, capsule, lifted_origin, horiz);
        if step_fwd.length_squared() <= 1e-8 {
            return None;
        }
        let settled_top = lifted_origin + step_fwd.as_dvec3();
        let drop_dist = lift + CAPSULE_SWEEP_HOVER_M + 0.02;
        let down = q.sweep_capsule(
            settled_top,
            capsule.hh,
            capsule.rad,
            -Vec3::Y * drop_dist,
            Some(self.entity),
        )?;
        let tread = probe_walkable_tread(q, settled_top, &down, step_fwd, self.entity)?;
        let current_feet_y = origin.y - capsule.hover_offset;
        let tread_step = (tread.point.y - current_feet_y) as f32;
        let new_feet_y =
            feet_y_from_down_sweep(settled_top.y, capsule.hh, capsule.rad, drop_dist, down.toi);
        let rise = (new_feet_y - current_feet_y) as f32;
        if !(tread_step <= max_step + 0.015 && (-0.01..=max_step + 0.01).contains(&rise)) {
            return None;
        }
        step_fwd.y = 0.0;
        Some(StepUpOutcome {
            total: safe + Vec3::new(step_fwd.x, rise.max(0.0), step_fwd.z),
            relevant: safe + step_fwd,
            remaining: Vec3::new(
                rem_after_safe.x - step_fwd.x,
                rem_after_safe.y.max(0.0),
                rem_after_safe.z - step_fwd.z,
            ),
        })
    }

    /// Downward capsule floor query (`UFloorQueryUtils::FindFloor`) with embedded-feet
    /// depenetration, perch radius validation, and narrower adjacent-wall edge rejection.
    fn find_floor_support(&self, q: &dyn PhysicsSceneQuery, down: f32) -> Option<FloorSupport> {
        let hh = self.current_half_height();
        let rad = self.capsule_radius;
        let origin = self.state.position + DVec3::Y * f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M);
        let sweep_dist = down + CAPSULE_SWEEP_HOVER_M + SHAPE_CAST_TARGET_DIST_M;
        let perch_rad = (rad * 0.60).clamp(0.08, rad);

        let full_hit =
            q.sweep_capsule(origin, hh, rad, -Vec3::Y * sweep_dist, Some(self.entity))?;
        if (full_hit.started_penetrating || full_hit.toi == 0.0)
            && let Some(pop) = q.support(self.state.position, 0.20, 0.02, self.entity)
            && pop.point.y > self.state.position.y
        {
            // Depenetrate upward if a rising floor or spawn embedded the feet slightly.
            return Some(FloorSupport {
                y: pop.point.y,
                normal: pop.normal,
                entity: pop.hit_entity,
            });
        }
        if let Some(tread) = probe_walkable_tread(q, origin, &full_hit, Vec3::ZERO, self.entity) {
            let floor_y = feet_y_from_down_sweep(origin.y, hh, rad, sweep_dist, full_hit.toi);
            let horiz_dist_sq = ((full_hit.point.x - origin.x).powi(2)
                + (full_hit.point.z - origin.z).powi(2)) as f32;
            let valid_perch = if horiz_dist_sq <= perch_rad * perch_rad {
                true
            } else {
                // Contact is near the outer capsule rim: accept if an inner perch sweep confirms
                // a lower stair tread/road within `max_step_height` (straddling a step),
                // otherwise reject so characters cleanly fall off tall cliffs.
                let perch_dist = self.max_step_height.max(0.22) + 0.08 + CAPSULE_SWEEP_HOVER_M;
                q.sweep_capsule(
                    origin,
                    hh,
                    perch_rad,
                    -Vec3::Y * perch_dist,
                    Some(self.entity),
                )
                .and_then(|ph| probe_walkable_tread(q, origin, &ph, Vec3::ZERO, self.entity))
                .is_some()
            };
            return valid_perch.then_some(FloorSupport {
                y: floor_y,
                normal: tread.normal,
                entity: tread.hit_entity.or(full_hit.hit_entity),
            });
        }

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
            return Some(FloorSupport {
                y: feet_y_from_down_sweep(origin.y, hh, inner_rad, sweep_dist, inner_hit.toi),
                normal: tread.normal,
                entity: tread.hit_entity.or(inner_hit.hit_entity),
            });
        }
        None
    }

    /// Optional ChaosMover-inspired downward gravitational reaction on dynamic floors.
    fn emit_floor_reaction(&mut self, q: &dyn PhysicsSceneQuery, floor: FloorSupport, dt: f32) {
        if !self.ground_reaction.enabled {
            return;
        }
        let Some(sup) = floor.entity else {
            return;
        };
        if q.body_kind(sup) != Some(BodyKind::Dynamic) {
            return;
        }
        let weight = self.ground_reaction.character_mass_kg
            * self.falling.gravity.abs()
            * self
                .ground_reaction
                .fractional_ground_reaction
                .clamp(0.0, 1.0);
        let impulse = (-floor.normal * (weight * dt))
            .clamp_length_max(self.ground_reaction.radial_force_limit * dt);
        self.push_reaction(sup, impulse);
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
        if can_snap {
            if let Some(q) = query {
                let down = if was_grounded {
                    self.max_step_height.max(0.22) + 0.02
                } else {
                    0.04
                };
                if let Some(floor) = self.find_floor_support(q, down) {
                    self.state.position.y = floor.y;
                    self.state.grounded = true;
                    self.state.ground_normal = floor.normal;
                    self.state.support = floor.entity;
                    self.emit_floor_reaction(q, floor, dt);
                    if let Some(kick) = floor.entity.and_then(|e| q.surface_impulse(e))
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
            } else if self.state.position.y <= 0. {
                self.state.position.y = 0.;
                self.state.grounded = true;
                self.state.ground_normal = Vec3::Y;
            }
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
