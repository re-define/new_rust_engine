//! Stateless contact queries and velocity proposals. The Mover may ask for
//! another proposal after a partial landing without advancing any timers.
use super::{Burst, BurstKind, ticks};
use engine_mover::{ControlStep, MoveContext, MoverSyncState};
use engine_physics::BodyKind;
use glam::{DVec3, Vec3};

pub(super) fn wall(step: &ControlStep<'_>, intent: Vec3) -> Option<Vec3> {
    let q = step.query?;
    // A toe near a lip is not a wall. Sample around the torso only on the
    // jump edge. Check the intended direction first to break ties at corners.
    let start = step.state.position + DVec3::Y * 0.68;
    let directions = [
        intent,
        Vec3::X,
        -Vec3::X,
        Vec3::Z,
        -Vec3::Z,
        Vec3::X + Vec3::Z,
        Vec3::X - Vec3::Z,
        -Vec3::X + Vec3::Z,
        -Vec3::X - Vec3::Z,
    ];
    directions
        .into_iter()
        .filter_map(|dir| {
            q.raycast(
                start,
                dir.try_normalize()?,
                step.radius + 0.22,
                Some(step.entity),
            )
        })
        .filter(|hit| {
            hit.normal.y.abs() < 0.22
                && hit.toi > 0.
                && hit
                    .hit_entity
                    .is_some_and(|e| q.body_kind(e) != Some(BodyKind::Dynamic))
        })
        .min_by(|a, b| a.toi.total_cmp(&b.toi))
        .and_then(|hit| hit.normal.with_y(0.).try_normalize())
}

pub(super) fn kick(step: &ControlStep<'_>, normal: Vec3, intent: Vec3, fatigue: f32) -> Vec3 {
    let normal_input = intent.dot(normal);
    let tangent = intent - normal_input * normal;
    let incoming = step.state.velocity.with_y(0.);
    let along = incoming - normal * incoming.dot(normal);
    let horizontal = normal * (6.2 + 2.4 * normal_input) + tangent * 5.5 + along * 0.5;
    let vertical = (step.jump_speed + 0.7 - normal_input * 1.4) * (1. - 0.64 * fatigue * fatigue);
    horizontal.clamp_length_max(15.).with_y(vertical)
}

fn downhill(state: &MoverSyncState) -> Vec3 {
    let normal = state.ground_normal;
    normal.with_y(0.) * normal.y
}

pub(super) fn on_slope(state: &MoverSyncState, intent: Vec3) -> bool {
    let slope = downhill(state);
    slope.length_squared() > 0.0025 && slope.dot(state.velocity.with_y(0.) + intent) >= 0.
}

#[derive(Clone)]
pub(super) struct Slide {
    light_drag: u32,
}

impl Slide {
    pub(super) fn new(grace_ms: u32) -> Self {
        Self {
            light_drag: ticks(grace_ms),
        }
    }

    pub(super) fn advance(&mut self, speed: f32, slope: bool) -> bool {
        self.light_drag = if slope {
            ticks(600)
        } else {
            self.light_drag.saturating_sub(1)
        };
        slope || speed > 2.5
    }

    pub(super) fn motion(&self, state: &MoverSyncState, ctx: MoveContext) -> Vec3 {
        let drag = if self.light_drag > 0 { 0.1875 } else { 3.1875 };
        let velocity = state.velocity.with_y(0.) * (-drag * ctx.dt).exp();
        (velocity + downhill(state) * (-ctx.gravity * ctx.dt)).clamp_length_max(24.)
    }
}

impl Burst {
    pub(super) fn motion(self, default: Vec3) -> Vec3 {
        match self.kind {
            BurstKind::Ground => {
                let age = self.age as f32 / super::GROUND_DASH as f32;
                let fade = ((age - 0.55) / 0.45).clamp(0., 1.);
                self.heading * (16.13 - 7.1 * fade * fade) + Vec3::Y * default.y
            }
            BurstKind::Air => self.heading,
            BurstKind::Down => self.heading.with_y(-22.),
        }
    }
}

pub(super) fn strafe(velocity: Vec3, intent: Vec3, ctx: MoveContext, boosted: bool) -> Vec3 {
    let Some(wish) = intent.try_normalize() else {
        return velocity;
    };
    // Limit speed only along the requested direction. A boosted jump keeps
    // its forward momentum and can be bent around a corner with lateral input.
    let max_along = super::RUN_SPEED * intent.length().min(1.) * ctx.speed_scale;
    let room = (max_along - velocity.dot(wish)).max(0.);
    let accel = if velocity.length() > 11.43 { 9. } else { 24. };
    let gain = if boosted { 1.3 } else { 1. };
    (velocity + wish * room.min(accel * gain * ctx.dt)).clamp_length_max(24.)
}
