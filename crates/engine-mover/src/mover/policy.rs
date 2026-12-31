//! Optional per-actor rules. State lives in the Mover checkpoint, never in
//! the host or a prediction loop. Collision remains authoritative.
use super::{MoverComponent, MoverInputCmd, MoverSyncState};
use crate::MoveContext;
use engine_core::EntityId;
use engine_physics::PhysicsSceneQuery;
use glam::Vec3;
use std::any::Any;

pub struct ControlStep<'a> {
    pub entity: EntityId,
    pub state: &'a MoverSyncState,
    pub query: Option<&'a dyn PhysicsSceneQuery>,
    pub dt: f32,
    pub jump_speed: f32,
    pub radius: f32,
    /// False when a low capsule cannot expand under the current ceiling.
    pub can_stand: bool,
}

#[derive(Default)]
pub struct ControlPlan {
    /// Explicit project launch, including its animation jump number. The
    /// built-in jump counter and maximum still govern ordinary jump presses.
    pub launch: Option<Launch>,
    /// Some(true) requests the low capsule without an automatic speed boost.
    /// None leaves the default timed slide alone.
    pub low: Option<bool>,
    /// Allow a grounded or airborne approach to a standable ledge only.
    pub mantle: bool,
}

pub struct Launch {
    pub velocity: Vec3,
    pub ordinal: u8,
}

/// An authoritative velocity proposal still goes through modifiers, layers
/// and sweeps. Animation samples it but may not replace it with a root delta.
pub struct VelocityOverride {
    pub linear: Vec3,
    pub dashing: bool,
}

pub trait MovementPolicy: Any + Send + Sync + SnapshotPolicy {
    /// Called once per admitted fixed step, even during a traversal. The
    /// command is local to this step. Never advance timers in velocity().
    fn plan(&mut self, step: ControlStep<'_>, cmd: &mut MoverInputCmd) -> ControlPlan;

    /// May run again after landing for the remainder of a step.
    fn velocity(
        &self,
        _state: &MoverSyncState,
        _cmd: &MoverInputCmd,
        _ctx: MoveContext,
        _default: Vec3,
    ) -> Option<VelocityOverride> {
        None
    }

    /// End buffered gestures without cancelling already accepted movement.
    fn clear_input(&mut self) {}

    /// Clear project-owned motion, counters and gestures on a discontinuity.
    fn teleport(&mut self);
}

pub trait SnapshotPolicy {
    fn snapshot(&self) -> Box<dyn MovementPolicy>;
}

impl<T: MovementPolicy + Clone> SnapshotPolicy for T {
    fn snapshot(&self) -> Box<dyn MovementPolicy> {
        Box::new(self.clone())
    }
}

impl Clone for Box<dyn MovementPolicy> {
    fn clone(&self) -> Self {
        self.as_ref().snapshot()
    }
}

impl MoverComponent {
    /// Single owner. Replacing the policy drops the old state and any edges
    /// captured under its input mapping.
    pub fn set_policy(&mut self, policy: Option<Box<dyn MovementPolicy>>) {
        self.clear_input();
        self.policy = policy;
    }

    pub fn policy<T: MovementPolicy>(&self) -> Option<&T> {
        (self.policy.as_deref()? as &dyn Any).downcast_ref()
    }

    pub fn clear_input(&mut self) {
        self.frame.pending_actions = 0;
        self.frame.pending_buttons = 0;
        self.frame.last_buttons = 0;
        if let Some(policy) = &mut self.policy {
            policy.clear_input();
        }
    }

    pub(super) fn plan_control(
        &mut self,
        cmd: &mut MoverInputCmd,
        query: Option<&dyn PhysicsSceneQuery>,
        dt: f32,
    ) -> ControlPlan {
        if self.policy.is_none() {
            return ControlPlan::default();
        }
        let step = ControlStep {
            entity: self.entity,
            state: &self.state,
            query,
            dt,
            radius: self.capsule_radius,
            jump_speed: self.jump_speed,
            can_stand: !self.sliding() || query.is_none_or(|q| self.can_stand(q)),
        };
        self.policy.as_mut().unwrap().plan(step, cmd)
    }
}
