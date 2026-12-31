//! Walkable floor support queries (`UFloorQueryUtils`), tread normal verification,
//! perch-radius validation, grounding resolution, and dynamic floor reaction impulses.

use super::sweep::{CAPSULE_SWEEP_HOVER_M, SHAPE_CAST_TARGET_DIST_M, SweepCapsule};
use super::{MoverComponent, WALKABLE_FLOOR_NORMAL_Y};
use crate::modes::ModeId;
use engine_core::EntityId;
use engine_physics::{BodyKind, PhysicsSceneQuery, QueryFilter, SweepHit};
use glam::{DVec3, Vec3};

/// Radius reduction for adjacent-wall rejection during downward floor sweeps (`UFloorQueryUtils`).
const FLOOR_EDGE_REJECT_M: f32 = 0.04;
/// Bound the reduction of a floor probe without growing a smaller character's capsule.
const MIN_REDUCED_RADIUS_M: f32 = 0.08;

#[derive(Clone, Copy)]
struct FloorSupport {
    y: f64,
    normal: Vec3,
    entity: Option<EntityId>,
}

#[inline]
pub(super) fn walkable_hit_normal(hit: &SweepHit) -> Option<Vec3> {
    if hit.normal.y >= WALKABLE_FLOOR_NORMAL_Y {
        Some(hit.normal)
    } else if hit.surface_normal.y >= WALKABLE_FLOOR_NORMAL_Y && hit.normal.y > 0.08 {
        Some(hit.surface_normal)
    } else {
        None
    }
}

#[inline]
pub(super) fn feet_y_from_down_sweep(
    origin_y: f64,
    hh: f32,
    rad: f32,
    sweep_dist: f32,
    toi: f32,
) -> f64 {
    let center_bot_y = (origin_y - f64::from(hh)) - f64::from(sweep_dist * toi);
    center_bot_y - f64::from(rad + SHAPE_CAST_TARGET_DIST_M)
}

/// Verify whether a capsule-hemisphere contact `hit` lies on a walkable surface or step tread edge.
/// When a rounded capsule bottom contacts a sharp horizontal step edge at offset `d`, the capsule's
/// radial normal has `normal.y = sqrt(R^2 - d^2) / R < WALKABLE_FLOOR_NORMAL_Y` even though the
/// step's top tread face is completely flat (`face_normal = +Y`). Probing `1.5 cm` inward across
/// the contacted edge distinguishes real walkable stair/curb treads from steep unwalkable wedges
/// and thin vertical barriers.
pub(super) fn probe_walkable_tread(
    q: &dyn PhysicsSceneQuery,
    capsule_center: DVec3,
    hit: &SweepHit,
    fallback_horiz_dir: Vec3,
    filter: QueryFilter,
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
    let tread = q.raycast_filtered(probe_origin, Vec3::NEG_Y, 0.06, filter)?;
    (!tread.started_penetrating
        && tread.normal.y >= WALKABLE_FLOOR_NORMAL_Y
        && (tread.point.y - hit.point.y).abs() <= 0.03)
        .then_some(tread)
}

impl MoverComponent {
    /// Downward capsule floor query (`UFloorQueryUtils::FindFloor`) with embedded-feet
    /// depenetration, perch radius validation, and narrower adjacent-wall edge rejection.
    fn find_floor_support(&self, q: &dyn PhysicsSceneQuery, down: f32) -> Option<FloorSupport> {
        let capsule = SweepCapsule::for_mover(self);
        let origin = capsule.hover_origin(self.state.position);
        let sweep_dist = down + CAPSULE_SWEEP_HOVER_M + SHAPE_CAST_TARGET_DIST_M;
        let perch_rad = (capsule.rad * 0.60)
            .max(MIN_REDUCED_RADIUS_M)
            .min(capsule.rad);
        let floor_filter = QueryFilter::ignoring(Some(self.entity)).walkable_only();

        let full_hit = q.sweep_capsule_filtered(
            origin,
            capsule.hh,
            capsule.rad,
            -Vec3::Y * sweep_dist,
            floor_filter,
        )?;
        if (full_hit.started_penetrating || full_hit.toi == 0.0)
            && let Some(pop) = q.support_filtered(self.state.position, 0.20, 0.02, floor_filter)
            && pop.point.y > self.state.position.y
        {
            // Depenetrate upward if a rising floor or spawn embedded the feet slightly.
            return Some(FloorSupport {
                y: pop.point.y,
                normal: pop.normal,
                entity: pop.hit_entity,
            });
        }
        if let Some(tread) = probe_walkable_tread(q, origin, &full_hit, Vec3::ZERO, floor_filter) {
            let floor_y =
                feet_y_from_down_sweep(origin.y, capsule.hh, capsule.rad, sweep_dist, full_hit.toi);
            let horiz_dist_sq = ((full_hit.point.x - origin.x).powi(2)
                + (full_hit.point.z - origin.z).powi(2)) as f32;
            let valid_perch = if horiz_dist_sq <= perch_rad * perch_rad {
                true
            } else {
                // Contact is near the outer capsule rim: accept if an inner perch sweep confirms
                // a lower stair tread/road within `max_step_height` (straddling a step),
                // otherwise reject so characters cleanly fall off tall cliffs.
                let perch_dist = self.max_step_height.max(0.22) + 0.08 + CAPSULE_SWEEP_HOVER_M;
                q.sweep_capsule_filtered(
                    origin,
                    capsule.hh,
                    perch_rad,
                    -Vec3::Y * perch_dist,
                    floor_filter,
                )
                .and_then(|ph| probe_walkable_tread(q, origin, &ph, Vec3::ZERO, floor_filter))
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
        let inner_rad = (capsule.rad - FLOOR_EDGE_REJECT_M).max(MIN_REDUCED_RADIUS_M);
        if inner_rad < capsule.rad
            && let Some(inner_hit) = q.sweep_capsule_filtered(
                origin,
                capsule.hh,
                inner_rad,
                -Vec3::Y * sweep_dist,
                floor_filter,
            )
            && let Some(tread) =
                probe_walkable_tread(q, origin, &inner_hit, Vec3::ZERO, floor_filter)
        {
            return Some(FloorSupport {
                y: feet_y_from_down_sweep(
                    origin.y,
                    capsule.hh,
                    inner_rad,
                    sweep_dist,
                    inner_hit.toi,
                ),
                normal: tread.normal,
                entity: tread.hit_entity.or(inner_hit.hit_entity),
            });
        }

        // Center line-trace fallback (`UFloorQueryUtils::ComputeFloorDist`): if both capsule
        // sweeps were blocked by an adjacent unwalkable vertical obstacle, still accept a true
        // walkable floor directly beneath the character center.
        q.support_filtered(
            self.state.position,
            CAPSULE_SWEEP_HOVER_M,
            down,
            floor_filter,
        )
        .map(|line_hit| FloorSupport {
            y: line_hit.point.y,
            normal: line_hit.normal,
            entity: line_hit.hit_entity,
        })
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
