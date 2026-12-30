mod scene_query;

pub use scene_query::{PhysicsSceneQuery, QueryFilter, SubstepQuery, SweepHit};

use crate::PhysicsShape;
use engine_core::EntityId;
pub use engine_core::time::PhysicsStamp;
use glam::{DVec3, Quat, Vec3};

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
    pub shape: PhysicsShape,
    pub mass: f32,
    pub friction: f32,
    pub restitution: f32,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
}

#[derive(Clone, Copy, Debug)]
pub struct ContactEvent {
    /// One-based index in this simulation submission. Contacts arrive in step order.
    pub substep: u32,
    pub entity_a: EntityId,
    pub entity_b: EntityId,
    pub normal: Vec3,
    pub point: DVec3,
    /// Signed approach speed (m/s) of A and B at the contact point, each
    /// positive towards the other body. Their sum is the closing speed.
    pub normal_speeds: [f32; 2],
    /// Solver normal impulse (N s), excluding tangential motion and warm starts.
    pub impulse: f32,
}

/// Sum contacts belonging to the same owner within a single fixed step.
/// Across steps report the peak and the final sample separately. In particular
/// two steps at 30 Hz must not double the strength of a persistent contact.
#[derive(Clone, Copy, Debug, Default)]
pub struct StepImpulses {
    substep: u32,
    current: f32,
    peak: f32,
}
impl StepImpulses {
    pub fn record(&mut self, event: &ContactEvent) {
        debug_assert!(event.substep >= self.substep && event.substep > 0);
        if self.substep != event.substep {
            self.substep = event.substep;
            self.current = 0.;
        }
        self.current += event.impulse;
        self.peak = self.peak.max(self.current);
    }
    pub fn peak(self) -> f32 {
        self.peak
    }
    /// An empty batch carries no observation. A step without a contact is a release.
    pub fn last(self, steps: u32) -> Option<f32> {
        (steps != 0).then_some(if self.substep == steps {
            self.current
        } else {
            0.
        })
    }
}

/// Generic trigger volume / impulse zone activation event emitted on overlap/contact.
#[derive(Clone, Copy, Debug)]
pub struct TriggerEvent {
    pub trigger_entity: EntityId,
    pub other_entity: EntityId,
    pub impulse_applied: Vec3,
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

/// Frame edits applied synchronously to scene queries, then moved into the solver queue.
#[derive(Clone, Debug, Default)]
pub struct PhysicsInputBuffer {
    pub joints: Vec<(EntityId, JointLink)>,
    pub remove_joints: Vec<EntityId>,
    pub drives: Vec<JointDrive>,
    pub spawn_bodies: Vec<PhysicsBodySpawn>,
    pub shape_changes: Vec<(EntityId, PhysicsShape)>,
    pub remove_bodies: Vec<EntityId>,
    /// Authored statics move immediately. Kinematic targets interpolate across fixed steps.
    pub pose_targets: Vec<(EntityId, DVec3, Quat)>,
    pub impulses: Vec<(EntityId, Vec3)>,
    /// Hard-reset teleports `(entity, world_pos)` when a dynamic body/character falls into an abyss.
    pub teleports: Vec<(EntityId, DVec3)>,
    /// Bone and owning actor, so a controller can exclude its own bone proxies.
    pub bone_owners: Vec<(EntityId, EntityId)>,
    /// Optional per-entity collision group bitmasks `(entity, memberships, filter)`.
    pub collision_filters: Vec<(EntityId, u32, u32)>,
    /// Optional generic trigger impulse zones `(trigger_entity, velocity_impulse)`.
    pub trigger_zones: Vec<(EntityId, Vec3)>,
    /// Bodies excluded from walkable floor and step-up queries (e.g. character capsules, bones).
    pub non_walkable: Vec<EntityId>,
    /// Optional LWC viewer world position to drive chunk-quantized Floating Origin rebasing (`128 m` grid).
    pub viewer_origin: Option<DVec3>,
}

impl PhysicsInputBuffer {
    pub fn clear(&mut self) {
        self.joints.clear();
        self.remove_joints.clear();
        self.drives.clear();
        self.spawn_bodies.clear();
        self.shape_changes.clear();
        self.remove_bodies.clear();
        self.pose_targets.clear();
        self.impulses.clear();
        self.teleports.clear();
        self.bone_owners.clear();
        self.collision_filters.clear();
        self.trigger_zones.clear();
        self.non_walkable.clear();
        self.viewer_origin = None;
    }
}

/// Completed-step state for a single active (or newly settled) dynamic rigid body.
#[derive(Clone, Copy, Debug)]
pub struct DynamicBodySample {
    pub entity: EntityId,
    pub position: DVec3,
    pub rotation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    /// Pose immediately before the final solver step for presentation interpolation.
    pub prev_position: DVec3,
    pub prev_rotation: Quat,
}

impl DynamicBodySample {
    /// Presentation-only interpolation between the previous and final fixed-step poses.
    #[inline]
    pub fn display_pose(&self, alpha: f32) -> (DVec3, Quat) {
        let a = alpha.clamp(0.0, 1.0);
        (
            self.prev_position.lerp(self.position, f64::from(a)),
            self.prev_rotation.slerp(self.rotation, a),
        )
    }
}

/// Only completed dynamics and events cross the simulation boundary.
#[derive(Clone, Debug, Default)]
pub struct PhysicsOutputBuffer {
    pub bodies: Vec<DynamicBodySample>,
    pub contacts: Vec<ContactEvent>,
    pub trigger_events: Vec<TriggerEvent>,
    /// Timestamp and interpolation pair belong to this result, even if the game is ahead.
    pub stamp: PhysicsStamp,
    pub active_body_count: u32,
    /// Current chunk-quantized LWC floating origin used by the physics solver.
    pub physics_origin: DVec3,
    pub step_ms: f32,
}

impl PhysicsOutputBuffer {
    /// Presentation only. Gameplay and scene queries read the current simulation state.
    pub fn display_pose(&self, index: usize) -> (DVec3, Quat) {
        self.bodies[index].display_pose(self.stamp.steps.alpha)
    }

    pub fn clear(&mut self) {
        self.stamp = PhysicsStamp::default();
        self.bodies.clear();
        self.contacts.clear();
        self.trigger_events.clear();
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
}

#[test]
fn impact_is_peak_of_step_sums_and_a_zero_step_is_not_a_release() {
    let mut samples = StepImpulses::default();
    let mut contact = ContactEvent {
        entity_a: EntityId::new(1, 1),
        entity_b: EntityId::new(2, 1),
        substep: 1,
        normal: Vec3::Y,
        point: DVec3::ZERO,
        normal_speeds: [0., 1.],
        impulse: 1.25,
    };
    assert_eq!(samples.last(0), None);
    samples.record(&contact);
    contact.entity_b = EntityId::new(3, 1);
    samples.record(&contact);
    contact.substep = 2;
    samples.record(&contact);
    assert_eq!(samples.peak(), 2.50);
    assert_eq!(samples.last(2), Some(1.25));
    assert_eq!(samples.last(3), Some(0.));
}
