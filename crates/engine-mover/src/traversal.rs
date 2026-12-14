//! Traversal probes see the current fixed step. Animation supplies a sampled, warped
//! root, while only the Mover can accept a path and move the collision capsule.
use crate::{ModeId, MoverComponent, MoverInputCmd, RootMotionDelta};
use engine_core::EntityId;
use engine_physics::{BodyKind, PhysicsSceneQuery};
use glam::{DVec3, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalKind {
    Vault,
    Mantle,
}

/// All distances are metres along the approach direction. Contacts are relative
/// to start, in world axes (right palm, left palm, right sole, left sole).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TraversalProbe {
    pub kind: TraversalKind,
    pub start: DVec3,
    pub forward: Vec3,
    pub start_yaw: f32,
    pub entry_speed: f32,
    pub radius: f32,
    pub face: f32,
    pub height: f32,
    /// Contiguous top depth, capped at the probe horizon.
    pub thickness: f32,
    pub support: DVec3,
    pub obstacle: EntityId,
    pub end: DVec3,
    pub landing: EntityId,
    pub contacts: [Vec3; 4],
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TraversalPath {
    pub probe: TraversalProbe,
    pub clip_id: u64,
    pub duration_s: f32,
}

/// Read-only animation data, shared by all controllers on the rig. The sample
/// is cumulative from the start, so a fixed tick can cut across warp windows.
pub trait TraversalMotion: Sync {
    fn choose(
        &self,
        probe: &TraversalProbe,
        admissible: &mut dyn FnMut(&TraversalPath) -> bool,
    ) -> Option<TraversalPath>;
    fn sample(&self, path: &TraversalPath, phase: f32) -> Option<RootMotionDelta>;
}

impl MoverComponent {
    pub fn sliding(&self) -> bool {
        self.state.active_mode == ModeId::Sliding
    }

    pub fn current_half_height(&self) -> f32 {
        if self.sliding() {
            self.sliding
                .capsule_half_height
                .min(self.capsule_half_height)
        } else {
            self.capsule_half_height
        }
    }

    pub fn slide_phase(&self) -> Option<f32> {
        self.sliding()
            .then(|| (self.state.mode_time / self.sliding.duration_s).min(1.))
    }

    fn can_stand(&self, q: &dyn PhysicsSceneQuery) -> bool {
        // The bottom hemisphere stays fixed. Sweeping the top hemisphere covers exactly
        // the space added by standing, including off-centre beams and slanted ceilings.
        let current = self.current_half_height();
        let top =
            self.state.position + DVec3::Y * f64::from(2. * current + self.capsule_radius + 0.01);
        let rise = 2. * (self.capsule_half_height - current);
        q.sweep_sphere(top, self.capsule_radius, Vec3::Y * rise, Some(self.entity))
            .is_none()
    }

    fn admissible(
        &self,
        path: &TraversalPath,
        q: &dyn PhysicsSceneQuery,
        motion: &dyn TraversalMotion,
    ) -> bool {
        let mut last = path.probe.start;
        let steps = (path.duration_s / engine_core::time::FIXED_DT).ceil() as u32;
        if !(1..=240).contains(&steps) {
            return false;
        }
        for i in 1..=steps {
            let phase = (i as f32 * engine_core::time::FIXED_DT / path.duration_s).min(1.);
            let Some(sample) = motion.sample(path, phase) else {
                return false;
            };
            let p = path.probe.start + sample.translation.as_dvec3();
            if !p.is_finite()
                || !sample.yaw_delta.is_finite()
                || q.sweep_capsule(
                    last + self.body_offset() + DVec3::Y * 0.01,
                    self.capsule_half_height,
                    self.capsule_radius,
                    (p - last).as_vec3(),
                    Some(self.entity),
                )
                .is_some()
            {
                return false;
            }
            last = p;
        }
        last.distance(path.probe.end) < 0.001
    }

    pub(crate) fn update_traversal(
        &mut self,
        input: &MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        motion: Option<&dyn TraversalMotion>,
    ) {
        if let Some(path) = self.state.traversal {
            let p = &path.probe;
            let still_there = |q: &dyn PhysicsSceneQuery, at, expected| {
                q.support(at, 0.08, 0.08, self.entity).is_some_and(|hit| {
                    hit.hit_entity == Some(expected) && (hit.point.y - at.y).abs() < 0.035
                })
            };
            if motion.is_none()
                || query.is_none_or(|q| {
                    !still_there(q, p.end, p.landing) || !still_there(q, p.support, p.obstacle)
                })
            {
                self.cancel_traversal();
            }
            return;
        }
        if self.sliding() {
            if (!self.state.grounded
                || input.jump_pressed
                || self.state.mode_time >= self.sliding.duration_s)
                && query.is_none_or(|q| self.can_stand(q))
            {
                self.events.slide_ended = true;
                self.state.active_mode = if self.state.grounded {
                    ModeId::Walking
                } else {
                    ModeId::Falling
                };
                self.state.mode_time = 0.;
            }
            return;
        }
        if !self.state.grounded
            || self.state.active_mode != ModeId::Walking
            || !self.layered_moves.is_empty()
        {
            return;
        }
        let intent = input.move_intent.with_y(0.);
        if input.slide_pressed
            && !input.jump_pressed
            && let Some(dir) = intent
                .try_normalize()
                .or_else(|| self.state.velocity.with_y(0.).try_normalize())
        {
            self.state.active_mode = ModeId::Sliding;
            self.state.mode_time = 0.;
            self.state.velocity = dir
                * self
                    .sliding
                    .entry_speed
                    .max(self.state.velocity.with_y(0.).length());
            self.events.slide_started = true;
            return;
        }
        if !input.vault_pressed
            && (!input.auto_traverse || input.jump_pressed || intent.length_squared() < 0.04)
        {
            return;
        }
        let (Some(q), Some(motion)) = (query, motion) else {
            return;
        };
        let reach = if input.vault_pressed { 1.55 } else { 1.15 };
        if let Some(probe) = self.probe_traversal(intent, q, reach)
            && let Some(path) = motion.choose(&probe, &mut |p| self.admissible(p, q, motion))
        {
            self.state.active_mode = match path.probe.kind {
                TraversalKind::Vault => {
                    self.events.vault_started = true;
                    ModeId::Vaulting
                }
                TraversalKind::Mantle => {
                    self.events.mantle_started = true;
                    ModeId::Mantling
                }
            };
            self.state.traversal = Some(path);
            self.state.grounded = false;
            self.state.mode_time = 0.;
        }
    }

    pub(crate) fn cancel_traversal(&mut self) {
        self.state.traversal = None;
        self.state.active_mode = ModeId::Falling;
        self.state.mode_time = 0.;
        self.state.velocity.y = self.state.velocity.y.min(0.);
    }

    /// Use the consumed displacement as the origin of the next delta. This
    /// avoids accumulating drift and handles a last partial animation sample.
    pub(crate) fn traversal_step(
        &self,
        motion: &dyn TraversalMotion,
        dt: f32,
    ) -> Option<RootMotionDelta> {
        let path = self.state.traversal.as_ref()?;
        let phase = ((self.state.mode_time + dt) / path.duration_s).min(1.);
        let sample = motion.sample(path, phase)?;
        let facing = self.state.orientation * Vec3::Z;
        let turn = path.probe.start_yaw + sample.yaw_delta - facing.x.atan2(facing.z);
        Some(RootMotionDelta {
            translation: sample.translation - (self.state.position - path.probe.start).as_vec3(),
            yaw_delta: turn.sin().atan2(turn.cos()),
        })
    }

    /// Classify the support *before* testing the trajectory. A wide but roofed ledge
    /// must not turn into a far-side jump when there is no clearance to stand.
    pub fn probe_traversal(
        &self,
        dir: Vec3,
        q: &dyn PhysicsSceneQuery,
        reach: f32,
    ) -> Option<TraversalProbe> {
        let fwd = dir.with_y(0.).try_normalize()?;
        let start = self.state.position;
        let offset = self.body_offset() + DVec3::Y * 0.01;
        let cast = |feet: DVec3, delta: Vec3| {
            q.sweep_capsule(
                feet + offset,
                self.capsule_half_height,
                self.capsule_radius,
                delta,
                Some(self.entity),
            )
        };
        let hit = cast(start, fwd * reach)?;
        let obstacle = hit.hit_entity?;
        if hit.normal.dot(fwd) > -0.55 || q.body_kind(obstacle) == Some(BodyKind::Dynamic) {
            return None;
        }
        let face = (hit.point - start).as_vec3().dot(fwd);
        if !face.is_finite() || face <= 0. {
            return None;
        }
        // A ceiling with a slide-sized gap is not a ledge. Confirm that the actor
        // would also hit this face at knee level, before testing the top.
        let radius = self.capsule_radius;
        q.sweep_sphere(
            start + DVec3::Y * f64::from(radius + 0.04),
            radius,
            fwd * (face + 0.05),
            Some(self.entity),
        )?;
        let lip = start + (fwd * (face + 0.08)).as_dvec3();
        let top = q.support(lip, 1.85, 0., self.entity)?;
        let height = (top.point.y - start.y) as f32;
        if !(0.25..=1.60).contains(&height)
            || q.body_kind(top.hit_entity?) == Some(BodyKind::Dynamic)
        {
            return None;
        }
        let supported = |p: DVec3| {
            q.support(p, 0.12, 0.12, self.entity).filter(|h| {
                h.hit_entity
                    .is_some_and(|id| q.body_kind(id) != Some(BodyKind::Dynamic))
            })
        };
        let side = fwd.cross(Vec3::Y);
        // A compound collider can contain the rail and its floor. Conversely a long
        // deck can be tiled across cells. Compare surface heights, not handle equality.
        let check_footprint = |center: DVec3| {
            [side, -side, fwd, -fwd]
                .into_iter()
                .all(|dir| supported(center + (dir * radius).as_dvec3()).is_some())
        };
        // Bracket the back edge of the first continuous walkable surface. A
        // height test also works for compound shapes and adjacent streamed tiles.
        let at_depth = |depth: f32| top.point + (fwd * (depth - 0.08)).as_dvec3();
        let mut thickness = 0.08_f32;
        while thickness < 4.8 {
            let mut next = (thickness + if thickness < 1. { 0.10 } else { 0.24 }).min(4.8_f32);
            if supported(at_depth(next)).is_some() {
                thickness = next;
                continue;
            }
            for _ in 0..6 {
                let mid = (thickness + next) * 0.5;
                if supported(at_depth(mid)).is_some() {
                    thickness = mid;
                } else {
                    next = mid;
                }
            }
            break;
        }
        let (floor, kind) = if thickness >= 3. * radius + 0.08 {
            (
                supported(at_depth(2. * radius + 0.08))?,
                TraversalKind::Mantle,
            )
        } else {
            if height > 1.25 || thickness > 2. * radius + 0.08 {
                return None;
            }
            let exit = start + (fwd * (face + thickness + 1.30)).as_dvec3();
            let floor = q.support(exit, 0.35, 0.45, self.entity)?;
            if top.point.y - floor.point.y < 0.2 {
                return None;
            }
            (floor, TraversalKind::Vault)
        };
        if !check_footprint(floor.point)
            || q.body_kind(floor.hit_entity?) == Some(BodyKind::Dynamic)
        {
            return None;
        }
        let contact = |p| supported(p).map(|h| (h.point - start).as_vec3());
        let palm = at_depth((thickness * 0.5).min(0.115));
        let lead = match kind {
            TraversalKind::Mantle => at_depth(radius),
            TraversalKind::Vault => floor.point + (fwd * 0.10).as_dvec3(),
        };
        let contacts = [
            contact(palm + (side * 0.20).as_dvec3())?,
            contact(palm - (side * 0.20).as_dvec3())?,
            contact(lead + (side * 0.13).as_dvec3())?,
            contact(floor.point - (side * 0.13).as_dvec3())?,
        ];
        let facing = self.state.orientation * Vec3::Z;
        Some(TraversalProbe {
            start,
            forward: fwd,
            start_yaw: facing.x.atan2(facing.z),
            entry_speed: self.state.velocity.dot(fwd).max(0.),
            radius,
            face,
            height,
            thickness,
            contacts,
            end: floor.point,
            support: top.point,
            obstacle: top.hit_entity?,
            landing: floor.hit_entity?,
            kind,
        })
    }
}
