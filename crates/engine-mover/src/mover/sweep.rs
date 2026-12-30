//! Capsule sweep-and-slide (`UGroundMovementUtils`), walkable ramp deflection,
//! grounded step-up climbing, skin depenetration, and dynamic push reaction impulses.

use super::ground::{feet_y_from_down_sweep, probe_walkable_tread, walkable_hit_normal};
use super::{MoverComponent, WALKABLE_FLOOR_NORMAL_Y};
use engine_physics::{BodyKind, PhysicsSceneQuery, QueryFilter, SweepHit};
use glam::{DVec3, Vec3};

/// Vertical hover offset used when starting horizontal capsule sweeps above a walkable floor.
pub(super) const CAPSULE_SWEEP_HOVER_M: f32 = 0.01;
/// Shape-cast target skin distance used by `QueryWorld::sweep_capsule_filtered`.
pub(super) const SHAPE_CAST_TARGET_DIST_M: f32 = 0.005;

#[derive(Clone, Copy)]
pub(super) struct SweepCapsule {
    pub(super) hh: f32,
    pub(super) rad: f32,
    pub(super) hover_offset: f64,
}

impl SweepCapsule {
    #[inline]
    pub(super) fn for_mover(mover: &MoverComponent) -> Self {
        let hh = mover.current_half_height();
        let rad = mover.capsule_radius;
        Self {
            hh,
            rad,
            hover_offset: f64::from(hh + rad + CAPSULE_SWEEP_HOVER_M),
        }
    }

    #[inline]
    pub(super) fn hover_origin(self, feet: DVec3) -> DVec3 {
        feet + DVec3::Y * self.hover_offset
    }
}

struct StepUpOutcome {
    total: Vec3,
    relevant: Vec3,
    remaining: Vec3,
}

struct SlideStep {
    nudge: Option<Vec3>,
    remaining: Vec3,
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
fn is_airborne_landing_hit(hit: &SweepHit, remaining: Vec3) -> bool {
    remaining.y < -1e-4
        && hit.toi > 0.05
        && hit.toi < 0.95
        && (hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y
            || hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y)
}

/// Project remaining horizontal travel onto a walkable ramp plane
/// (`UGroundMovementUtils::ComputeDeflectedMoveOntoRamp`).
fn deflect_onto_ramp(
    rem_after_safe: Vec3,
    ramp_normal: Vec3,
    max_step_height: f32,
) -> Option<Vec3> {
    let rem_h = rem_after_safe.with_y(0.0);
    if rem_h.length_squared() > 1e-10 {
        let ramp_y = -(ramp_normal.x * rem_h.x + ramp_normal.z * rem_h.z) / ramp_normal.y;
        let mut deflected = Vec3::new(rem_h.x, ramp_y, rem_h.z);
        if max_step_height > 0.01 && deflected.y > max_step_height {
            deflected *= max_step_height / deflected.y;
        }
        Some(deflected)
    } else {
        None
    }
}

/// Project remaining motion along a contacted surface (`UGroundMovementUtils::TryWalkToSlideAlongSurface`),
/// keeping grounded walkers from climbing unwalkable barriers and nudging clear of the `5 mm` skin band.
fn slide_along_surface(
    hit: &SweepHit,
    was_grounded: bool,
    traversing: bool,
    safe: Vec3,
    remaining: Vec3,
) -> SlideStep {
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
        let projected = if inward < -1e-6 {
            remaining - slide_normal * inward
        } else {
            remaining
        };
        return SlideStep {
            nudge: Some(slide_normal * nudge_dist),
            remaining: projected,
        };
    }

    SlideStep {
        nudge: None,
        remaining: remaining - slide_normal * inward,
    }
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
        let capsule = SweepCapsule::for_mover(self);
        let mut origin = capsule.hover_origin(self.state.position);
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
            if !was_grounded && !traversing && iter == 0 && is_airborne_landing_hit(&hit, remaining)
            {
                total_delta += safe;
                relevant_delta += safe;
                landing_toi = Some(hit.toi);
                break;
            }

            // 1. Walkable ramp deflection (`ComputeDeflectedMoveOntoRamp`).
            if was_grounded
                && !traversing
                && !hit.started_penetrating
                && hit.toi > 0.0
                && let Some(rn) = walkable_hit_normal(&hit)
            {
                total_delta += safe;
                relevant_delta += safe;
                origin += safe.as_dvec3();
                match deflect_onto_ramp(remaining - safe, rn, self.max_step_height) {
                    Some(deflected) => {
                        remaining = deflected;
                        continue;
                    }
                    None => break,
                }
            }

            // 2. Grounded auto step-up (`TryMoveToStepUp`):
            // handles both vertical risers and rounded lower-hemisphere contacts on low curbs/stairs
            // where `0 < hit.normal.y < WALKABLE_FLOOR_NORMAL_Y` (or `hit.toi == 0.0`).
            let current_feet_y = origin.y - capsule.hover_offset;
            let upper_cyl_top_y = current_feet_y + f64::from(capsule.rad + 2.0 * capsule.hh);
            if was_grounded
                && !traversing
                && self.max_step_height > 0.01
                && hit.hit_entity.is_none_or(|e| q.can_step_up(e))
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

            // 3. Surface slide and skin depenetration (`TryWalkToSlideAlongSurface`).
            total_delta += safe;
            relevant_delta += safe;
            origin += safe.as_dvec3();
            remaining -= safe;

            let slide = slide_along_surface(&hit, was_grounded, traversing, safe, remaining);
            remaining = slide.remaining;
            if let Some(nudge) = slide.nudge {
                origin += nudge.as_dvec3();
                total_delta += nudge;
                continue;
            }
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
        let Some(push_dir) = (-hit.normal).with_y(0.0).try_normalize() else {
            return;
        };
        let approach_speed = (remaining / dt).dot(push_dir).max(0.0);
        if approach_speed > 0.05 {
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
        let Some(wall_n) = fwd_hit.normal.with_y(0.0).try_normalize() else {
            return first;
        };
        let inward = rem_fwd.dot(wall_n);
        if inward < 0.0 {
            let slide_h = rem_fwd - wall_n * inward;
            if slide_h.length_squared() > 1e-10 && slide_h.dot(horiz) > 0.0 {
                let mid = lifted_origin + first.as_dvec3();
                let second = q
                    .sweep_capsule(mid, capsule.hh, capsule.rad, slide_h, Some(self.entity))
                    .map_or(slide_h, |h2| safe_sweep_delta(slide_h, h2.toi));
                return first + second;
            }
        }
        first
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
        let floor_filter = QueryFilter::ignoring(Some(self.entity)).walkable_only();
        let down = q.sweep_capsule_filtered(
            settled_top,
            capsule.hh,
            capsule.rad,
            -Vec3::Y * drop_dist,
            floor_filter,
        )?;
        let tread = probe_walkable_tread(q, settled_top, &down, step_fwd, floor_filter)?;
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
}
