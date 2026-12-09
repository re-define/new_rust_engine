use engine_assets::ColliderShape;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Static,
    Kinematic,
    Dynamic,
    /// Dynamic upright-locked rigid-body character capsule driven by steering forces + gravity + impacts.
    DynamicCharacter,
}

#[derive(Clone, Copy, Debug)]
pub struct PhysicsBodySpawn {
    pub entity: EntityId,
    pub kind: BodyKind,
    pub position: DVec3,
    pub rotation: Quat,
    pub shape: ColliderShape,
    pub mass: f32,
    pub friction: f32,
    pub restitution: f32,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    pub is_spring_pad: bool,
    pub spring_impulse: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct ContactEvent {
    pub entity_a: EntityId,
    pub entity_b: EntityId,
    pub normal: Vec3,
    pub point: DVec3,
    pub impulse: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct SweepHit {
    pub toi: f32,
    pub normal: Vec3,
    pub point: DVec3,
    pub hit_entity: Option<EntityId>,
}

/// Written by Game Thread at end of Frame N -> consumed by Physics Thread for Frame N+1 step.
#[derive(Clone, Debug, Default)]
pub struct PhysicsInputBuffer {
    pub spawn_bodies: Vec<PhysicsBodySpawn>,
    pub remove_bodies: Vec<EntityId>,
    pub kinematic_targets: Vec<(EntityId, DVec3, Quat)>,
    pub impulses: Vec<(EntityId, Vec3)>,
    /// Desired horizontal locomotion velocities `(entity, desired_vel_xz)` for `DynamicCharacter` bodies.
    pub character_drives: Vec<(EntityId, Vec3)>,
    /// Hard-reset teleports `(entity, world_pos)` when a dynamic body/character falls into an abyss.
    pub teleports: Vec<(EntityId, DVec3)>,
}

impl PhysicsInputBuffer {
    pub fn clear(&mut self) {
        self.spawn_bodies.clear();
        self.remove_bodies.clear();
        self.kinematic_targets.clear();
        self.impulses.clear();
        self.character_drives.clear();
        self.teleports.clear();
    }
}

/// Written by Physics Thread after stepping -> consumed by Game Thread at start of Frame N+1
/// to drive dynamic transforms, Mover collision adjudication, UAF feedback, and impact audio.
#[derive(Clone, Debug, Default)]
pub struct PhysicsOutputBuffer {
    pub dynamic_transforms: Vec<(EntityId, DVec3, Quat, Vec3)>,
    pub contacts: Vec<ContactEvent>,
    pub active_body_count: u32,
    pub step_ms: f32,
}

impl PhysicsOutputBuffer {
    pub fn clear(&mut self) {
        self.dynamic_transforms.clear();
        self.contacts.clear();
    }
}

/// Read-only spatial query view consumed by Mover 2.0 for deterministic Sweep & Slide adjudication.
pub trait PhysicsSceneQuery: Send + Sync {
    fn raycast_down(&self, origin: DVec3, max_dist: f32, ignore: Option<EntityId>) -> Option<SweepHit>;
    fn sweep_capsule(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit>;
}

/// Pluggable physics backend interface (default: `RapierBackend`).
pub trait PhysicsBackend: Send + 'static {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer);
    fn step(&mut self, fixed_dt: f32);
    fn write_outputs(&self, outputs: &mut PhysicsOutputBuffer);
    fn scene_query(&self) -> &dyn PhysicsSceneQuery;
}
