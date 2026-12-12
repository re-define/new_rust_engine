use engine_assets::ColliderShape;
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Static,
    Kinematic,
    Dynamic,
}

#[derive(Clone, Debug)]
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
}

#[derive(Clone, Copy, Debug)]
pub struct ContactEvent {
    pub entity_a: EntityId,
    pub entity_b: EntityId,
    pub normal: Vec3,
    pub point: DVec3,
    pub impulse: f32,
}

/// Generic trigger volume / impulse zone activation event emitted on overlap/contact
/// (replaces hardcoded game-specific spring-pad rules inside the physics solver).
#[derive(Clone, Copy, Debug)]
pub struct TriggerEvent {
    pub trigger_entity: EntityId,
    pub other_entity: EntityId,
    pub impulse_applied: Vec3,
}

#[derive(Clone, Copy, Debug)]
pub struct SweepHit {
    pub toi: f32,
    pub normal: Vec3,
    pub point: DVec3,
    pub hit_entity: Option<EntityId>,
}

/// A child may have one inbound spherical joint. Anchor positions are body-local.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointLink {
    pub parent: EntityId,
    pub parent_anchor: Vec3,
    pub child_anchor: Vec3,
    pub angular_limit: Option<f32>,
}
#[derive(Clone, Copy, Debug)]
pub struct JointDrive {
    pub child: EntityId,
    pub relative_rotation: Quat,
    pub stiffness: f32,
    pub damping: f32,
}

/// Written by Game Thread at end of Frame N -> consumed by Physics Thread for Frame N+1 step.
#[derive(Clone, Debug, Default)]
pub struct PhysicsInputBuffer {
    pub joints: Vec<(EntityId, JointLink)>,
    pub remove_joints: Vec<EntityId>,
    pub drives: Vec<JointDrive>,
    pub spawn_bodies: Vec<PhysicsBodySpawn>,
    pub remove_bodies: Vec<EntityId>,
    pub kinematic_targets: Vec<(EntityId, DVec3, Quat)>,
    pub impulses: Vec<(EntityId, Vec3)>,
    /// Hard-reset teleports `(entity, world_pos)` when a dynamic body/character falls into an abyss.
    pub teleports: Vec<(EntityId, DVec3)>,
    /// Bone and owning actor, so a controller can exclude its own bone proxies.
    pub bone_owners: Vec<(EntityId, EntityId)>,
    /// Optional per-entity collision group bitmasks `(entity, memberships, filter)`.
    pub collision_filters: Vec<(EntityId, u32, u32)>,
    /// Optional generic trigger impulse zones `(trigger_entity, velocity_impulse)`.
    pub trigger_zones: Vec<(EntityId, Vec3)>,
    /// Optional LWC viewer world position to drive chunk-quantized Floating Origin rebasing (`128 m` grid).
    pub viewer_origin: Option<DVec3>,
}

impl PhysicsInputBuffer {
    pub fn clear(&mut self) {
        self.joints.clear();
        self.remove_joints.clear();
        self.drives.clear();
        self.spawn_bodies.clear();
        self.remove_bodies.clear();
        self.kinematic_targets.clear();
        self.impulses.clear();
        self.teleports.clear();
        self.bone_owners.clear();
        self.collision_filters.clear();
        self.trigger_zones.clear();
        self.viewer_origin = None;
    }
}

/// Written by Physics Thread after stepping -> consumed by Game Thread at start of Frame N+1
/// to drive dynamic transforms, Mover collision adjudication, UAF feedback, and impact audio.
#[derive(Clone, Default)]
pub struct PhysicsOutputBuffer {
    pub dynamic_transforms: Vec<(EntityId, DVec3, Quat, Vec3)>,
    pub angular_velocities: Vec<Vec3>,
    /// Poses immediately before the final solver step, aligned with dynamic_transforms.
    pub previous_dynamic: Vec<(DVec3, Quat)>,
    pub contacts: Vec<ContactEvent>,
    pub trigger_events: Vec<TriggerEvent>,
    /// Double-buffered read-only spatial query snapshot (`ExternalStructuresQueue` pattern)
    /// consumed safely by Game Thread `MoverComponent` & `FootIkTrait` with zero locks!
    pub query_snapshot: Option<Arc<dyn PhysicsSceneQuery>>,
    /// Exact fixed-step render interpolation factor `accumulator / fixed_dt` in `[0, 1)`.
    pub interpolation_alpha: f32,
    pub substeps_executed: u32,
    pub joint_count: u32,
    pub active_body_count: u32,
    pub sleeping_body_count: u32,
    /// Current chunk-quantized LWC floating origin used by the physics solver.
    pub physics_origin: DVec3,
    pub step_ms: f32,
    /// CPU time spent building or refitting an immutable query snapshot. Zero on reuse.
    pub query_clone_ms: f32,
    /// None on a full rebuild or an unchanged snapshot, otherwise the refit count.
    pub refitted_colliders: Option<usize>,
}

impl std::fmt::Debug for PhysicsOutputBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhysicsOutputBuffer")
            .field("dynamic_transforms", &self.dynamic_transforms.len())
            .field("contacts", &self.contacts.len())
            .field("trigger_events", &self.trigger_events.len())
            .field("has_query_snapshot", &self.query_snapshot.is_some())
            .field("interpolation_alpha", &self.interpolation_alpha)
            .field("substeps_executed", &self.substeps_executed)
            .field("active_body_count", &self.active_body_count)
            .field("sleeping_body_count", &self.sleeping_body_count)
            .field("physics_origin", &self.physics_origin)
            .field("step_ms", &self.step_ms)
            .field("query_clone_ms", &self.query_clone_ms)
            .finish()
    }
}

impl PhysicsOutputBuffer {
    /// Presentation only. Gameplay and scene queries read the current simulation state.
    pub fn display_pose(&self, index: usize) -> (DVec3, Quat) {
        let (_, pos, rot, _) = self.dynamic_transforms[index];
        let Some(&(previous, orientation)) = self.previous_dynamic.get(index) else {
            return (pos, rot);
        };
        let alpha = self.interpolation_alpha.clamp(0., 1.);
        (
            previous.lerp(pos, alpha as f64),
            orientation.slerp(rot, alpha),
        )
    }

    pub fn clear(&mut self) {
        self.dynamic_transforms.clear();
        self.previous_dynamic.clear();
        self.angular_velocities.clear();
        self.refitted_colliders = None;
        self.contacts.clear();
        self.trigger_events.clear();
        self.query_snapshot = None;
        self.query_clone_ms = 0.;
    }
}

/// Read-only spatial query view consumed by Mover 2.0 & FootIK for deterministic Sweep & Slide adjudication.
pub trait PhysicsSceneQuery: std::any::Any + Send + Sync {
    /// Direction is normalized here. TOI is distance in meters.
    fn raycast(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit>;
    fn overlap_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        ignore: Option<EntityId>,
        hits: &mut Vec<EntityId>,
    );
    fn sweep_sphere(
        &self,
        origin: DVec3,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.sweep_capsule(origin, 0., radius, delta, ignore)
    }
    /// Support and spring surfaces are queried by character controllers.
    fn surface_impulse(&self, _entity: EntityId) -> Option<Vec3> {
        None
    }
    fn support(
        &self,
        feet: DVec3,
        step_up: f32,
        step_down: f32,
        ignore: EntityId,
    ) -> Option<SweepHit> {
        self.raycast_down(
            feet + DVec3::Y * f64::from(step_up),
            step_up + step_down,
            Some(ignore),
        )
        .filter(|h| h.normal.y >= 0.65)
    }
    fn raycast_down(
        &self,
        origin: DVec3,
        max_dist: f32,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit> {
        self.raycast(origin, Vec3::NEG_Y, max_dist, ignore)
    }
    /// TOI is a fraction of delta.
    fn sweep_capsule(
        &self,
        origin: DVec3,
        half_height: f32,
        radius: f32,
        delta: Vec3,
        ignore: Option<EntityId>,
    ) -> Option<SweepHit>;
}

/// Both actor controllers and Rapier consume the same fixed-rate clock.
/// Store the remainder in steps to keep fractional frames stable at high refresh rates.
#[derive(Default)]
pub struct SimulationClock {
    remainder: f64,
}

impl SimulationClock {
    pub const STEP: f32 = 1.0 / 60.0;

    pub fn advance(&mut self, dt: f32) -> u32 {
        self.remainder = (self.remainder + f64::from(dt.clamp(0., 0.05)) * 60.).min(4.);
        let steps = (self.remainder + 1e-6).floor() as u32;
        self.remainder = (self.remainder - f64::from(steps)).max(0.);
        steps
    }

    pub fn alpha(&self) -> f32 {
        self.remainder as f32
    }
}

/// Pluggable physics backend interface (default: `RapierBackend`).
pub trait PhysicsBackend: Send + 'static {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer);
    fn step(&mut self, fixed_dt: f32);
    fn advance(&mut self, inputs: &PhysicsInputBuffer, fixed_dt: f32, steps: u32) {
        self.sync_inputs(inputs);
        for _ in 0..steps {
            self.step(fixed_dt);
        }
    }
    fn write_outputs(&mut self, outputs: &mut PhysicsOutputBuffer);
    fn scene_query(&self) -> &dyn PhysicsSceneQuery;
}
