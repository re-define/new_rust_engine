//! UE6-modeled `InstantMovementEffect`, `MovementModifier` (with hierarchical `GameplayTag`
//! cancellation & unified `StanceModifier`), and rollback-safe `SimBlackboard`.

use crate::modes::ModeId;
use crate::mover::{MoverSyncState, ProposedMove};
use engine_core::{EntityId, GameplayTag, GameplayTagContainer, GameplayTagRegistry};
use glam::{DVec3, Vec3};
use serde::{Deserialize, Serialize};

/// Cached ground sweep result stored on [`SimBlackboard`] (mirrors UE6 `FFloorCheckResult`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FloorCheckResult {
    pub blocking_hit: bool,
    pub walkable_floor: bool,
    pub floor_dist: f32,
    pub hit_normal: Vec3,
    pub surface_normal: Vec3,
    pub hit_point: DVec3,
    pub support_entity: Option<EntityId>,
}

/// Cached moving-platform base state for tangential velocity inheritance on departure
/// (mirrors UE6 `FRelativeBaseInfo` / `UBasedMovementUtils`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelativeBaseAnchor {
    pub support: EntityId,
    pub base_velocity: Vec3,
    pub base_yaw_rate: f32,
}

/// Rollback-safe per-Mover simulation blackboard (mirrors UE6 `UMoverBlackboard`).
/// Snapshotted and restored atomically with `MoverCheckpoint`.
#[derive(Clone, Debug, PartialEq)]
pub struct SimBlackboard {
    pub last_floor: FloorCheckResult,
    pub relative_base: Option<RelativeBaseAnchor>,
    pub active_tags: GameplayTagContainer,
    pub speed_scale: f32,
    pub capsule_half_height_override: Option<f32>,
    scalars: Vec<(u64, f32)>,
}

impl Default for SimBlackboard {
    fn default() -> Self {
        Self {
            last_floor: FloorCheckResult::default(),
            relative_base: None,
            active_tags: GameplayTagContainer::new(),
            speed_scale: 1.0,
            capsule_half_height_override: None,
            scalars: Vec::new(),
        }
    }
}

impl SimBlackboard {
    #[inline]
    pub fn set_scalar(&mut self, key: &str, value: f32) {
        let hash = engine_core::fnv1a_64(key.as_bytes());
        if let Some((_, existing)) = self.scalars.iter_mut().find(|(k, _)| *k == hash) {
            *existing = value;
        } else {
            self.scalars.push((hash, value));
        }
    }

    #[inline]
    pub fn get_scalar(&self, key: &str) -> Option<f32> {
        let hash = engine_core::fnv1a_64(key.as_bytes());
        self.scalars
            .iter()
            .find_map(|&(k, v)| (k == hash).then_some(v))
    }

    #[inline]
    pub fn remove_scalar(&mut self, key: &str) -> bool {
        let hash = engine_core::fnv1a_64(key.as_bytes());
        if let Some(pos) = self.scalars.iter().position(|&(k, _)| k == hash) {
            self.scalars.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Recompute aggregate modifier outputs (`active_tags`, `speed_scale`, `capsule_half_height_override`).
    pub(crate) fn reset_modifier_aggregates(&mut self) {
        self.active_tags = GameplayTagContainer::new();
        self.speed_scale = 1.0;
        self.capsule_half_height_override = None;
    }
}

/// Clone helper for rollbackable [`InstantMovementEffect`] trait objects.
pub trait SnapshotInstantEffect {
    fn snapshot(&self) -> Box<dyn InstantMovementEffect>;
}
impl<T: InstantMovementEffect + Clone> SnapshotInstantEffect for T {
    fn snapshot(&self) -> Box<dyn InstantMovementEffect> {
        Box::new(self.clone())
    }
}
impl Clone for Box<dyn InstantMovementEffect> {
    fn clone(&self) -> Self {
        self.as_ref().snapshot()
    }
}

/// Atomic single-tick movement impulse/state mutation queued ahead of step integration
/// (mirrors UE6 `FInstantMovementEffect`).
pub trait InstantMovementEffect: SnapshotInstantEffect + Send + Sync + 'static {
    fn apply(&self, state: &mut MoverSyncState, blackboard: &mut SimBlackboard);
}

/// Built-in instant upward/directional jump impulse effect.
#[derive(Clone, Copy, Debug)]
pub struct JumpImpulseEffect {
    pub upward_speed: f32,
}

impl InstantMovementEffect for JumpImpulseEffect {
    fn apply(&self, state: &mut MoverSyncState, blackboard: &mut SimBlackboard) {
        state.velocity.y = self.upward_speed;
        state.grounded = false;
        state.support = None;
        state.active_mode = ModeId::FALLING;
        state.mode_time = 0.0;
        blackboard.last_floor.walkable_floor = false;
    }
}

/// Built-in instant velocity impulse (e.g. knockback, launch pad, recoil).
#[derive(Clone, Copy, Debug)]
pub struct KnockbackImpulseEffect {
    pub impulse_velocity: Vec3,
    pub override_existing: bool,
}

impl InstantMovementEffect for KnockbackImpulseEffect {
    fn apply(&self, state: &mut MoverSyncState, _blackboard: &mut SimBlackboard) {
        if self.override_existing {
            state.velocity = self.impulse_velocity;
        } else {
            state.velocity += self.impulse_velocity;
        }
        if state.velocity.y > 0.1 {
            state.grounded = false;
            state.support = None;
            state.active_mode = ModeId::FALLING;
            state.mode_time = 0.0;
        }
    }
}

/// Built-in instant rollback-safe position/orientation teleport effect.
#[derive(Clone, Copy, Debug)]
pub struct TeleportEffect {
    pub position: DVec3,
    pub orientation: Option<glam::Quat>,
    pub reset_velocity: bool,
}

impl InstantMovementEffect for TeleportEffect {
    fn apply(&self, state: &mut MoverSyncState, blackboard: &mut SimBlackboard) {
        state.position = self.position;
        if let Some(rot) = self.orientation {
            state.orientation = rot.normalize();
        }
        if self.reset_velocity {
            state.velocity = Vec3::ZERO;
        }
        state.support = None;
        blackboard.relative_base = None;
    }
}

/// Opaque handle returned when attaching a [`MovementModifier`] to a `MoverComponent`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModifierHandle(pub u64);

/// Clone helper for rollbackable [`MovementModifier`] trait objects.
pub trait SnapshotModifier {
    fn snapshot(&self) -> Box<dyn MovementModifier>;
}
impl<T: MovementModifier + Clone> SnapshotModifier for T {
    fn snapshot(&self) -> Box<dyn MovementModifier> {
        Box::new(self.clone())
    }
}
impl Clone for Box<dyn MovementModifier> {
    fn clone(&self) -> Self {
        self.as_ref().snapshot()
    }
}

/// Persistent or timed locomotion modifier influencing stance, speed, tags, or proposed moves
/// (mirrors UE6 `FMovementModifierBase`).
pub trait MovementModifier: SnapshotModifier + Send + Sync + 'static {
    /// Semantic tags active while this modifier is mounted (supports hierarchical cancellation).
    fn tags(&self) -> &[GameplayTag] {
        &[]
    }

    /// Remaining duration in seconds (`None` = indefinite until explicitly cancelled).
    fn remaining_s(&self) -> Option<f32> {
        None
    }

    /// Advance timer by `dt`; return `true` when expired and ready for removal.
    fn tick(&mut self, _state: &MoverSyncState, _dt: f32) -> bool {
        false
    }

    /// Apply modifier contributions onto [`SimBlackboard`] (speed scale, capsule half-height, tags).
    fn contribute_blackboard(&self, blackboard: &mut SimBlackboard) {
        for &tag in self.tags() {
            blackboard.active_tags.add(tag);
        }
    }

    /// Optional hook to adjust a `MovementMode`'s proposed velocity/yaw before sweeping.
    fn modify_move(&self, _state: &MoverSyncState, _proposed: &mut ProposedMove) {}

    /// Called once when the modifier is removed (expired or cancelled).
    fn on_end(&mut self, _state: &mut MoverSyncState, _blackboard: &mut SimBlackboard) {}
}

/// Unified crouch/slide stance modifier replacing hardcoded crouch/slide capsule height & speed
/// scaling (mirrors UE6 `FStanceModifier`).
#[derive(Clone, Debug)]
pub struct StanceModifier {
    pub capsule_half_height: f32,
    pub speed_scale: f32,
    pub remaining_s: Option<f32>,
    pub tags: Vec<GameplayTag>,
}

impl StanceModifier {
    pub fn crouch(capsule_half_height: f32, speed_scale: f32, tag: GameplayTag) -> Self {
        Self {
            capsule_half_height,
            speed_scale: speed_scale.clamp(0.05, 2.0),
            remaining_s: None,
            tags: if tag.is_valid() { vec![tag] } else { Vec::new() },
        }
    }

    pub fn timed(
        capsule_half_height: f32,
        speed_scale: f32,
        duration_s: f32,
        tag: GameplayTag,
    ) -> Self {
        Self {
            capsule_half_height,
            speed_scale: speed_scale.clamp(0.05, 2.0),
            remaining_s: Some(duration_s.max(0.0)),
            tags: if tag.is_valid() { vec![tag] } else { Vec::new() },
        }
    }
}

impl MovementModifier for StanceModifier {
    fn tags(&self) -> &[GameplayTag] {
        &self.tags
    }

    fn remaining_s(&self) -> Option<f32> {
        self.remaining_s
    }

    fn tick(&mut self, _state: &MoverSyncState, dt: f32) -> bool {
        if let Some(rem) = &mut self.remaining_s {
            *rem -= dt;
            *rem <= 0.0
        } else {
            false
        }
    }

    fn contribute_blackboard(&self, blackboard: &mut SimBlackboard) {
        for &tag in &self.tags {
            blackboard.active_tags.add(tag);
        }
        blackboard.speed_scale *= self.speed_scale;
        blackboard.capsule_half_height_override = Some(
            blackboard
                .capsule_half_height_override
                .map_or(self.capsule_half_height, |cur| {
                    cur.min(self.capsule_half_height)
                }),
        );
    }

    fn modify_move(&self, _state: &MoverSyncState, proposed: &mut ProposedMove) {
        let vy = proposed.linear_velocity.y;
        proposed.linear_velocity.x *= self.speed_scale;
        proposed.linear_velocity.z *= self.speed_scale;
        proposed.linear_velocity.y = vy;
    }
}

#[derive(Clone)]
pub(crate) struct ActiveModifier {
    pub(crate) handle: ModifierHandle,
    pub(crate) modifier: Box<dyn MovementModifier>,
}

impl ActiveModifier {
    pub(crate) fn matches_tag_hierarchical(
        &self,
        cancel_tag: GameplayTag,
        registry: &GameplayTagRegistry,
    ) -> bool {
        self.modifier
            .tags()
            .iter()
            .any(|&t| registry.matches(t, cancel_tag))
    }

    pub(crate) fn matches_exact_tag(&self, cancel_tag: GameplayTag) -> bool {
        self.modifier.tags().contains(&cancel_tag)
    }
}
