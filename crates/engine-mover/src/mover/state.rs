//! Pure Mover 2.0 value contracts (`MoverSyncState`, `MoverInputCmd`, `ProposedMove`,
//! `MovementEvents`, `GroundReactionConfig`) plus shared root-motion and yaw helpers.

use super::GraphMove;
use crate::TraversalPath;
use crate::layered::MixMode;
use crate::modes::ModeId;
use engine_core::EntityId;
use engine_core::motion::{MotionCommand, RootMotionDelta};
use glam::{DVec3, Quat, Vec3};
use serde::{Deserialize, Serialize};

#[inline]
pub(super) fn add_root_motion(dst: &mut RootMotionDelta, src: RootMotionDelta) {
    dst.translation += src.translation;
    dst.yaw_delta += src.yaw_delta;
}

#[inline]
pub(super) fn add_opt_root_motion(dst: &mut Option<RootMotionDelta>, src: RootMotionDelta) {
    add_root_motion(dst.get_or_insert_with(Default::default), src);
}

#[inline]
pub(crate) fn yaw_of(rot: Quat) -> f32 {
    let forward = rot * Vec3::Z;
    forward.x.atan2(forward.z)
}

#[inline]
pub(super) fn rotate_yaw(rot: Quat, yaw_delta: f32) -> Quat {
    (Quat::from_rotation_y(yaw_delta) * rot).normalize()
}

#[inline]
pub(crate) fn slerp_yaw_toward(rot: Quat, dir: Vec3, dt: f32) -> Quat {
    let target = Quat::from_rotation_y(dir.x.atan2(dir.z));
    rot.slerp(target, (dt * 10.0).min(1.0))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MovementEvents {
    pub jump: u8,
    pub landed: bool,
    pub landing_speed: f32,
    pub vault_started: bool,
    pub mantle_started: bool,
    pub slide_started: bool,
    pub slide_ended: bool,
    /// Root displacement actually accepted by collision over this frame.
    pub traversal_root: RootMotionDelta,
    /// Accumulated collision-authoritative delta for program-driven substeps.
    pub motion_root: Option<RootMotionDelta>,
}

impl MovementEvents {
    pub(super) fn accumulate(&mut self, step: Self) {
        if step.jump > 0 {
            self.jump = step.jump;
        }
        if step.landed {
            self.landed = true;
            self.landing_speed = step.landing_speed;
        }
        self.vault_started |= step.vault_started;
        self.mantle_started |= step.mantle_started;
        self.slide_started |= step.slide_started;
        self.slide_ended |= step.slide_ended;
        add_root_motion(&mut self.traversal_root, step.traversal_root);
        if let Some(delta) = step.motion_root {
            add_opt_root_motion(&mut self.motion_root, delta);
        }
    }
}

/// Authoritative Mover 2.0 state (pure data; safe to snapshot, network, or rollback).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct MoverSyncState {
    pub position: DVec3,
    pub orientation: Quat,
    pub velocity: Vec3,
    pub active_mode: ModeId,
    pub grounded: bool,
    pub ground_normal: Vec3,
    #[serde(default)]
    pub support: Option<EntityId>,
    pub mode_time: f32,
    #[serde(default)]
    pub jumps: u8,
    #[serde(default)]
    pub traversal: Option<TraversalPath>,
    #[serde(default)]
    pub dashing: bool,
}

impl Default for MoverSyncState {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            orientation: Quat::IDENTITY,
            velocity: Vec3::ZERO,
            active_mode: ModeId::WALKING,
            grounded: true,
            ground_normal: Vec3::Y,
            support: None,
            mode_time: 0.0,
            jumps: 0,
            traversal: None,
            dashing: false,
        }
    }
}

/// Project-defined slots. An edge may be true while held is false, e.g. a
/// complete tap sampled between presentation frames.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActionButtons {
    held: u32,
    pub(super) pressed: u32,
}

impl ActionButtons {
    pub fn set(&mut self, slot: u32, held: bool, pressed: bool) {
        assert!(slot < u32::BITS, "invalid action slot");
        let bit = 1 << slot;
        self.held = (self.held & !bit) | (u32::from(held) << slot);
        self.pressed = (self.pressed & !bit) | (u32::from(pressed) << slot);
    }

    pub fn held(self, slot: u32) -> bool {
        slot < u32::BITS && self.held & (1 << slot) != 0
    }

    pub fn pressed(self, slot: u32) -> bool {
        slot < u32::BITS && self.pressed & (1 << slot) != 0
    }

    pub fn clear_edges(&mut self) {
        self.pressed = 0;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MoverInputCmd {
    pub actions: ActionButtons,
    pub move_intent: Vec3, // world-space XZ desired direction (magnitude 0..1)
    pub look_dir: Vec3,
    pub jump_pressed: bool,
    pub vault_pressed: bool,
    /// Continuously test approach geometry while walking towards an obstacle.
    pub auto_traverse: bool,
    pub slide_pressed: bool,
    pub sprint_down: bool,
    pub warped_root_motion: Option<RootMotionDelta>,
    pub animation: Option<MotionCommand>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ProposedMove {
    pub linear_velocity: Vec3,
    pub delta_yaw: f32,
}

impl ProposedMove {
    pub(super) fn mix(&mut self, mode: MixMode, next: Self) {
        match mode {
            MixMode::Additive => {
                self.linear_velocity += next.linear_velocity;
                self.delta_yaw += next.delta_yaw;
            }
            MixMode::Override => *self = next,
            MixMode::Blend(w) => {
                let w = w.clamp(0., 1.);
                self.linear_velocity = self.linear_velocity.lerp(next.linear_velocity, w);
                self.delta_yaw += (next.delta_yaw - self.delta_yaw) * w;
            }
        }
    }

    pub(super) fn delta(self, dt: f32) -> RootMotionDelta {
        RootMotionDelta {
            translation: self.linear_velocity * dt,
            yaw_delta: self.delta_yaw,
        }
    }

    pub(super) fn apply_graph(
        &mut self,
        motion: GraphMove,
        dt: f32,
    ) -> Option<(RootMotionDelta, bool)> {
        let delta = motion.delta;
        if !delta.translation.is_finite()
            || !delta.yaw_delta.is_finite()
            || matches!(motion.mix, MixMode::Blend(w) if !(0.0..=1.0).contains(&w))
        {
            return None;
        }
        let mut mixed = *self;
        mixed.mix(
            motion.mix,
            Self {
                linear_velocity: delta.translation / dt,
                delta_yaw: delta.yaw_delta,
            },
        );
        if motion.preserve_vertical {
            mixed.linear_velocity.y = self.linear_velocity.y;
        }
        if !mixed.linear_velocity.is_finite() || !mixed.delta_yaw.is_finite() {
            return None;
        }
        *self = mixed;
        Some((delta, motion.drive_facing))
    }
}

/// Optional UE6 ChaosMover-inspired physical reaction parameters for dynamic body contacts.
/// When enabled, standing on or pushing into `BodyKind::Dynamic` rigid bodies emits clamped
/// reaction impulses collected via `MoverComponent::drain_reactions` for `PhysicsInputBuffer::impulses`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundReactionConfig {
    pub enabled: bool,
    /// Simulated character mass (kg) used for downward gravitational support reaction.
    pub character_mass_kg: f32,
    /// Fraction `[0.0, 1.0]` of character weight transferred onto dynamic support surfaces.
    pub fractional_ground_reaction: f32,
    /// Maximum horizontal radial push force (N) exerted when walking into a dynamic body.
    pub radial_force_limit: f32,
}

impl Default for GroundReactionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            character_mass_kg: 75.0,
            fractional_ground_reaction: 0.85,
            radial_force_limit: 400.0,
        }
    }
}
