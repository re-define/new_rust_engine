//! Traversal probes see the current fixed step. Animation supplies a sampled, warped
//! root, while only the Mover can accept a path and move the collision capsule.
use crate::mover::yaw_of;
use crate::{
    ModeId, MoverComponent, MoverInputCmd, RootMotionDelta, TraversalKind, TraversalMotion,
    TraversalPath, TraversalProbe,
};
use engine_core::time::FIXED_DT;
use engine_physics::{BodyKind, PhysicsSceneQuery, SweepHit};
use glam::{DVec3, Vec3};

const TOP_LIP_INSET_M: f32 = 0.08;

#[inline]
fn top_at_depth(top_point: DVec3, fwd: Vec3, depth: f32) -> DVec3 {
    top_point + (fwd * (depth - TOP_LIP_INSET_M)).as_dvec3()
}

struct ObstacleTop {
    face: f32,
    height: f32,
    thickness: f32,
    top: SweepHit,
}

impl MoverComponent {
    pub fn sliding(&self) -> bool {
        self.state.active_mode == ModeId::SLIDING
    }

    pub fn current_half_height(&self) -> f32 {
        let mut hh = self.capsule_half_height;
        if let Some(override_hh) = self.blackboard.capsule_half_height_override {
            hh = hh.min(override_hh);
        }
        if self.sliding() {
            hh = hh.min(self.sliding.capsule_half_height);
        }
        hh
    }

    pub fn slide_phase(&self) -> Option<f32> {
        self.sliding()
            .then(|| (self.state.mode_time / self.sliding.duration_s).min(1.))
    }

    pub(crate) fn can_stand(&self, q: &dyn PhysicsSceneQuery) -> bool {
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
        let offset = self.body_offset() + DVec3::Y * 0.01;
        let steps = (path.duration_s / FIXED_DT).ceil() as u32;
        if !(1..=240).contains(&steps) {
            return false;
        }
        for i in 1..=steps {
            let phase = (i as f32 * FIXED_DT / path.duration_s).min(1.);
            let Some(sample) = motion.sample(path, phase) else {
                return false;
            };
            let p = path.probe.start + sample.translation.as_dvec3();
            if !p.is_finite()
                || !sample.yaw_delta.is_finite()
                || q.sweep_capsule(
                    last + offset,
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
        plan: &crate::ControlPlan,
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
                || plan
                    .low
                    .map_or(self.state.mode_time >= self.sliding.duration_s, |low| !low))
                && query.is_none_or(|q| self.can_stand(q))
            {
                self.events.slide_ended = true;
                self.enter_mode(if self.state.grounded {
                    ModeId::WALKING
                } else {
                    ModeId::FALLING
                });
            }
            return;
        }
        let walking = self.state.grounded && self.state.active_mode == ModeId::WALKING;
        let air_mantle = plan.mantle && self.state.active_mode == ModeId::FALLING;
        if !(walking || air_mantle) || !self.layered_moves.is_empty() {
            return;
        }
        if walking && plan.low == Some(true) && !input.jump_pressed {
            self.enter_mode(ModeId::SLIDING);
            self.events.slide_started = true;
            return;
        }
        let intent = input.move_intent.with_y(0.);
        if walking
            && input.slide_pressed
            && !input.jump_pressed
            && let Some(dir) = intent
                .try_normalize()
                .or_else(|| self.state.velocity.with_y(0.).try_normalize())
        {
            self.enter_mode(ModeId::SLIDING);
            self.state.velocity = dir
                * self
                    .sliding
                    .entry_speed
                    .max(self.state.velocity.with_y(0.).length());
            self.events.slide_started = true;
            return;
        }
        if !plan.mantle
            && !input.vault_pressed
            && (!input.auto_traverse || input.jump_pressed || intent.length_squared() < 0.04)
        {
            return;
        }
        let (Some(q), Some(motion)) = (query, motion) else {
            return;
        };
        let reach = if plan.mantle {
            0.47
        } else if input.vault_pressed {
            1.55
        } else {
            1.15
        };
        let probe_dir = if intent.length_squared() >= 1e-4 {
            intent
        } else {
            self.state.orientation * Vec3::Z
        };
        if let Some(probe) = self.probe_traversal(probe_dir, q, reach)
            && (!plan.mantle || probe.kind == TraversalKind::Mantle)
            && let Some(path) = motion.choose(&probe, &mut |p| self.admissible(p, q, motion))
        {
            let mode = match path.probe.kind {
                TraversalKind::Vault => {
                    self.events.vault_started = true;
                    ModeId::VAULTING
                }
                TraversalKind::Mantle => {
                    self.events.mantle_started = true;
                    ModeId::MANTLING
                }
            };
            self.enter_mode(mode);
            self.state.traversal = Some(path);
            self.state.grounded = false;
        }
    }

    pub(crate) fn cancel_traversal(&mut self) {
        self.enter_mode(ModeId::FALLING);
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
        let turn = path.probe.start_yaw + sample.yaw_delta - yaw_of(self.state.orientation);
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
        let obstacle = self.probe_obstacle_top(fwd, q, reach)?;
        let (floor, kind) = self.classify_landing(fwd, &obstacle, q)?;
        let contacts = self.probe_contacts(fwd, &obstacle, floor.point, kind, q)?;
        Some(TraversalProbe {
            start: self.state.position,
            forward: fwd,
            start_yaw: yaw_of(self.state.orientation),
            entry_speed: self.state.velocity.dot(fwd).max(0.),
            radius: self.capsule_radius,
            face: obstacle.face,
            height: obstacle.height,
            thickness: obstacle.thickness,
            contacts,
            end: floor.point,
            support: obstacle.top.point,
            obstacle: obstacle.top.hit_entity?,
            landing: floor.hit_entity?,
            kind,
        })
    }

    fn supported_non_dynamic(&self, q: &dyn PhysicsSceneQuery, point: DVec3) -> Option<SweepHit> {
        q.support(point, 0.12, 0.12, self.entity).filter(|h| {
            h.hit_entity
                .is_some_and(|id| q.body_kind(id) != Some(BodyKind::Dynamic))
        })
    }

    fn probe_obstacle_top(
        &self,
        fwd: Vec3,
        q: &dyn PhysicsSceneQuery,
        reach: f32,
    ) -> Option<ObstacleTop> {
        let start = self.state.position;
        let offset = self.body_offset() + DVec3::Y * 0.01;
        let hit = q.sweep_capsule(
            start + offset,
            self.capsule_half_height,
            self.capsule_radius,
            fwd * reach,
            Some(self.entity),
        )?;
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
        let lip = start + (fwd * (face + TOP_LIP_INSET_M)).as_dvec3();
        let top = q.support(lip, 1.85, 0., self.entity)?;
        let height = (top.point.y - start.y) as f32;
        if !(0.25..=1.60).contains(&height)
            || q.body_kind(top.hit_entity?) == Some(BodyKind::Dynamic)
        {
            return None;
        }
        let thickness = self.measure_top_thickness(top.point, fwd, q);
        Some(ObstacleTop {
            face,
            height,
            thickness,
            top,
        })
    }

    /// Bracket the back edge of the first continuous walkable surface. A
    /// height test also works for compound shapes and adjacent streamed tiles.
    fn measure_top_thickness(&self, top_point: DVec3, fwd: Vec3, q: &dyn PhysicsSceneQuery) -> f32 {
        let mut thickness = TOP_LIP_INSET_M;
        while thickness < 4.8 {
            let mut next = (thickness + if thickness < 1. { 0.10 } else { 0.24 }).min(4.8_f32);
            if self
                .supported_non_dynamic(q, top_at_depth(top_point, fwd, next))
                .is_some()
            {
                thickness = next;
                continue;
            }
            for _ in 0..6 {
                let mid = (thickness + next) * 0.5;
                if self
                    .supported_non_dynamic(q, top_at_depth(top_point, fwd, mid))
                    .is_some()
                {
                    thickness = mid;
                } else {
                    next = mid;
                }
            }
            break;
        }
        thickness
    }

    fn classify_landing(
        &self,
        fwd: Vec3,
        obstacle: &ObstacleTop,
        q: &dyn PhysicsSceneQuery,
    ) -> Option<(SweepHit, TraversalKind)> {
        let radius = self.capsule_radius;
        let probe_vault_floor = || -> Option<SweepHit> {
            if obstacle.height > 1.25 {
                return None;
            }
            let exit = self.state.position
                + (fwd * (obstacle.face + obstacle.thickness + 1.30)).as_dvec3();
            let floor = q.support(exit, 0.35, 0.45, self.entity)?;
            (obstacle.top.point.y - floor.point.y >= 0.2).then_some(floor)
        };
        let min_mantle_depth = 2. * radius + TOP_LIP_INSET_M;
        let (floor, kind) = if obstacle.thickness >= min_mantle_depth {
            // Cover both wide ledges (>= 3r + 0.08) and intermediate walls (2r + 0.08 .. 3r + 0.08)
            // so obstacles in that band no longer fall into a vault/mantle dead zone.
            let land_depth = (obstacle.thickness - radius).clamp(radius, min_mantle_depth);
            if let Some(ledge) =
                self.supported_non_dynamic(q, top_at_depth(obstacle.top.point, fwd, land_depth))
            {
                (ledge, TraversalKind::Mantle)
            } else {
                (probe_vault_floor()?, TraversalKind::Vault)
            }
        } else {
            (probe_vault_floor()?, TraversalKind::Vault)
        };
        // A compound collider can contain the rail and its floor. Conversely a long
        // deck can be tiled across cells. Compare surface heights, not handle equality.
        let side = fwd.cross(Vec3::Y);
        let footprint_ok = [side, -side, fwd, -fwd].into_iter().all(|dir| {
            self.supported_non_dynamic(q, floor.point + (dir * radius).as_dvec3())
                .is_some()
        });
        if !footprint_ok || q.body_kind(floor.hit_entity?) == Some(BodyKind::Dynamic) {
            return None;
        }
        Some((floor, kind))
    }

    fn probe_contacts(
        &self,
        fwd: Vec3,
        obstacle: &ObstacleTop,
        floor_point: DVec3,
        kind: TraversalKind,
        q: &dyn PhysicsSceneQuery,
    ) -> Option<[Vec3; 4]> {
        let start = self.state.position;
        let side = fwd.cross(Vec3::Y);
        let contact = |p| {
            self.supported_non_dynamic(q, p)
                .map(|h| (h.point - start).as_vec3())
        };
        let palm = top_at_depth(
            obstacle.top.point,
            fwd,
            (obstacle.thickness * 0.5).min(0.115),
        );
        let lead = match kind {
            TraversalKind::Mantle => top_at_depth(obstacle.top.point, fwd, self.capsule_radius),
            TraversalKind::Vault => floor_point + (fwd * 0.10).as_dvec3(),
        };
        Some([
            contact(palm + (side * 0.20).as_dvec3())?,
            contact(palm - (side * 0.20).as_dvec3())?,
            contact(lead + (side * 0.13).as_dvec3())?,
            contact(floor_point - (side * 0.13).as_dvec3())?,
        ])
    }
}
