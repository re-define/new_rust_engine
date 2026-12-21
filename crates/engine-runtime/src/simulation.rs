//! Activity, controller registration, and decoupled module-owned simulation activation.
use crate::NpcAgent;
use engine_core::{ActivationBand, EntityId};
use engine_mover::MoverActivationConfig;
use engine_physics::PhysicsActivationConfig;
use engine_uaf::UafActivationConfig;
use engine_world::{Commands, SystemActivity, World};
use glam::{DVec3, Vec3};
mod bodies;
pub(crate) use bodies::BodyBindings;

/// Composite per-module simulation activation policies completely decoupled from
/// `engine-world` 3-state spatial cell residency (`Unloaded / Loaded / Activated`).
/// Each module independently decides whether `Activated` entities simulate.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SimulationActivationConfig {
    pub physics: PhysicsActivationConfig,
    pub animation: UafActivationConfig,
    pub mover: MoverActivationConfig,
    pub ai: ActivationBand,
    /// Outer distance for low-rate background AI / 250-bucket MassLOD ticks.
    pub background_ai_m: f32,
}

impl Default for SimulationActivationConfig {
    fn default() -> Self {
        Self {
            physics: PhysicsActivationConfig::default(),
            animation: UafActivationConfig::default(),
            mover: MoverActivationConfig::default(),
            ai: ActivationBand::new(128.0, 144.0),
            background_ai_m: 256.0,
        }
    }
}

impl SimulationActivationConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.physics.validate()?;
        self.animation.validate()?;
        self.mover.validate()?;
        self.ai.validate()?;
        anyhow::ensure!(
            self.background_ai_m.is_finite() && self.background_ai_m >= 0.0,
            "simulation.background_ai_m must be finite and nonnegative"
        );
        Ok(())
    }

    #[inline]
    pub fn max_agent_enter_m(&self) -> f32 {
        self.physics
            .body
            .enter_m
            .max(self.animation.active.enter_m)
            .max(self.mover.active.enter_m)
            .max(self.ai.enter_m)
    }

    /// Independently evaluate all 4 simulation domains for an `Activated` agent.
    #[inline]
    pub fn evaluate_agent(
        &self,
        pos: DVec3,
        primary: DVec3,
        extras: &[DVec3],
        was: SystemActivity,
    ) -> SystemActivity {
        SystemActivity {
            physics: self.physics.body_active(pos, primary, extras, was.physics),
            animation: self
                .animation
                .should_activate(pos, primary, extras, was.animation),
            mover: self.mover.should_activate(pos, primary, extras, was.mover),
            ai: self.ai.contains_xz(pos, primary, extras, was.ai),
        }
    }
}

/// A dormant actor may initialize its display palette without enabling
/// a controller or registering a transient physics body.
#[derive(Clone, Copy, Debug)]
pub struct AgentPolicy {
    pub enabled: bool,
    /// Optional upper bound for non-critical display poses. Zero uses screen size only.
    pub max_pose_hz: f32,
}
impl Default for AgentPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_pose_hz: 0.,
        }
    }
}
impl AgentPolicy {
    pub(crate) fn interval(self, base: f32, critical: bool) -> f32 {
        if critical {
            0.
        } else if self.max_pose_hz.is_finite() && self.max_pose_hz > 0. {
            base.max(1. / self.max_pose_hz.clamp(1., 240.))
        } else {
            base
        }
    }
}

/// Slot in the dense handle list, valid after lifecycle reconciliation.
pub struct AgentActivity {
    pub(crate) slot: usize,
    pub systems: SystemActivity,
    pub resumed: bool,
    pub pose_resumed: bool,
    // A bridge can support actors across multiple cells. Retain the owner
    // when the collider becomes dormant or its handle is retired.
    pub support: Option<glam::IVec3>,
    ground: Option<EntityId>,
}
impl NpcAgent {
    /// Install during a spawn or a streaming commit. AgentActivity indexes
    /// newly installed components before movement and physics are submitted.
    pub fn install(self, world: &mut World) -> bool {
        self.install_at(world, usize::MAX)
    }
    /// Defer installation from a read system. A cancelled cell or a second
    /// request for the same live actor cannot bind a replacement generation.
    pub fn enqueue(self, commands: &mut Commands) {
        commands.edit_entity(self.entity, move |world, _| {
            self.install(world);
        });
    }
    fn install_at(self, world: &mut World, slot: usize) -> bool {
        use engine_core::EntityTags;
        let id = self.entity;
        let Some(row) = world.get_row(id) else {
            return false;
        };
        if world.component::<AgentActivity>(id).is_some()
            || self.mover.entity != id
            || self.uaf.entity != id
        {
            return false;
        }
        let Some(recipe) = bodies::BodyRecipe::new(
            world,
            engine_physics::PhysicsBodySpawn {
                entity: id,
                kind: engine_physics::BodyKind::Kinematic,
                position: self.mover.state.position + self.mover.body_offset(),
                rotation: self.mover.state.orientation,
                shape: engine_assets::ColliderShape::CapsuleY {
                    half_height: self.mover.capsule_half_height,
                    radius: self.mover.capsule_radius,
                }
                .into(),
                mass: 0.,
                friction: 0.3,
                restitution: 0.,
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
            },
        ) else {
            return false;
        };
        let controller = crate::AgentController {
            behavior: self.behavior,
            mesh_root_rot: self.mesh_root_rot,
            warp_targets: self.warp_targets,
        };
        let activity = AgentActivity {
            slot,
            systems: SystemActivity::NONE,
            resumed: false,
            pose_resumed: false,
            support: None,
            ground: None,
        };
        let policy = world
            .component::<AgentPolicy>(id)
            .copied()
            .unwrap_or_default();
        if !world.insert_bundle(
            id,
            (activity, self.mover, self.uaf, controller, policy, recipe),
        ) {
            return false;
        }
        let mut tags = row.tags
            | EntityTags::KINEMATIC
            | EntityTags::MOVABLE
            | EntityTags::MOVER_ENABLED
            | EntityTags::PHYSICS_CAPABLE;
        // Activation is the job of AgentActivity. A late command or an actor
        // outside the simulation radius must not enter the solver for one tick.
        tags.remove(EntityTags::DYNAMIC_BODY | EntityTags::PHYSICS_ACTIVE);
        world.set_tags(id, tags);
        true
    }
}
pub(crate) fn bind_agent(world: &mut World, npc: NpcAgent, roster: &mut Vec<EntityId>) -> bool {
    let id = npc.entity;
    if !npc.install_at(world, roster.len()) {
        return false;
    }
    roster.push(id);
    true
}
/// Owned attachments are retired with the owner's generation. Ordinary scene graph
/// children remain independent and may be reparented.
pub struct AgentPart(pub EntityId);
mod agents;
pub use agents::AgentCounts;
pub(crate) use agents::AgentSets;

#[cfg(test)]
mod tests;
