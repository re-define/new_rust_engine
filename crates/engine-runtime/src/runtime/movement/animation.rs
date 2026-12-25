//! Bridge the two independent runtimes using a graph borrowed from the ECS
//! row. Movement owns collision; UAF owns node memory and both pose endpoints.
use super::*;
#[cfg(test)]
mod tests;
use engine_mover::{GraphMove, GraphStep, ModeId, MoverSyncState, ResolvedStep, StepGraph};
use engine_uaf::{GraphDrive, StepRig};

/// Scene input hook. Called once for each admitted tick, before graph Update.
/// Use the graph's handles to drive parameters, events or dynamic layers.
pub struct AgentGraphStep<'a> {
    pub id: u64,
    pub dt: f32,
    pub state: &'a MoverSyncState,
    pub command: &'a engine_mover::MoverInputCmd,
    pub bank: &'a MotionBank,
    pub actor: &'a mut UafInstance,
}

pub(crate) struct FixedJob<'a> {
    pub actor: &'a mut UafInstance,
    pub rig: Option<StepRig<'a>>,
    pub stack: &'a TraitStack,
    pub mount: Quat,
    pub targets: &'a [WarpTarget],
}

pub(crate) struct Driver<'a, 'rig> {
    pub job: &'a mut FixedJob<'rig>,
    pub behavior: &'a mut dyn AgentBehavior,
    pub bank: &'a MotionBank,
    pub hint: Option<(&'static str, f32)>,
    pub jump_speed: f32,
    pub pending: bool,
}

#[derive(Clone, Copy)]
struct Inputs<'a> {
    bank: &'a MotionBank,
    mount: Quat,
    targets: &'a [WarpTarget],
    legs: [[f32; 2]; 2],
    jump_speed: f32,
}
impl<'a> Inputs<'a> {
    fn context(
        self,
        state: &MoverSyncState,
        trajectory: TrajectoryPrediction,
    ) -> UafEvalContext<'a> {
        UafEvalContext {
            dt: engine_core::time::FIXED_DT,
            world_pos: state.position,
            world_rot: state.orientation,
            mesh_to_world: state.orientation * self.mount,
            trajectory,
            warp_targets: self.targets,
            bank: self.bank,
            leg_bone_lengths: self.legs,
            physics: PhysicsAnimFeedback {
                grounded: state.grounded,
                velocity: state.velocity,
                jumps: state.jumps,
                jump_speed: self.jump_speed,
                dashing: state.dashing,
                ..Default::default()
            },
        }
    }
}

impl<'a, 'rig> Driver<'a, 'rig>
where
    'rig: 'a,
{
    fn inputs(&self) -> Inputs<'a> {
        Inputs {
            bank: self.bank,
            mount: self.job.mount,
            targets: self.job.targets,
            legs: self
                .job
                .rig
                .map_or([[0.4, 0.4]; 2], |rig| rig.binding.leg_bone_lengths),
            jump_speed: self.jump_speed,
        }
    }
    fn update(
        &mut self,
        id: u64,
        ctx: &mut UafEvalContext,
    ) -> Option<engine_mover::RootMotionDelta> {
        let actor = &mut *self.job.actor;
        (ctx.physics.impact_impulse, ctx.physics.impact_end) = actor.take_simulation_impact();
        self.job.stack.update_step(id, ctx, actor, self.job.rig)
    }
}

impl StepGraph for Driver<'_, '_> {
    fn propose(&mut self, s: GraphStep<'_>) -> Option<GraphMove> {
        let actor = &mut *self.job.actor;
        let mode = actor.simulation()?.drive();
        crate::runtime::animation::set_gait(actor, self.bank, self.hint, s.state.velocity);
        self.behavior.animation_step(AgentGraphStep {
            id: s.step_id,
            dt: s.dt,
            state: s.state,
            command: s.command,
            bank: self.bank,
            actor,
        });
        self.pending = false;
        let GraphDrive::RootMotion { mix, drive_facing } = mode else {
            return None;
        };
        if !s.can_drive || s.state.active_mode != ModeId::WALKING || !s.state.grounded {
            return None;
        }
        let mut ctx = self.inputs().context(s.state, s.trajectory);
        let delta = self.update(s.step_id, &mut ctx)?;
        // Convert root-motion translation from authored mesh space into Mover world space
        // via full 3D conjugation `R_world * R_mount * R_world^-1 * delta`, preserving exact
        // SO(3) mapping for both yaw offsets and Z-up/Y-up `mesh_root_rot` mounts.
        let mover_delta = engine_mover::RootMotionDelta {
            translation: s.state.orientation
                * (self.job.mount * (s.state.orientation.inverse() * delta.translation)),
            yaw_delta: delta.yaw_delta,
        };
        self.pending = true;
        Some(GraphMove {
            delta: mover_delta,
            mix,
            drive_facing,
            preserve_vertical: true,
        })
    }

    fn resolve(&mut self, s: ResolvedStep<'_>) {
        let id = s.report.step_id;
        let mut ctx = self.inputs().context(s.state, s.trajectory);
        let physics = &mut ctx.physics;
        physics.landed = s.events.landed;
        physics.landing_speed = s.events.landing_speed;
        physics.slide_phase = s.slide_phase;
        physics.motion = s.report.sample;
        physics.motion_root = s.events.motion_root;
        physics.traversal_root = s.events.traversal_root;
        physics.traversal = s.report.traversal.as_ref().map(|path| {
            engine_uaf::TraversalPose::new(
                path,
                path.duration_s * s.report.traversal_phase,
                ctx.world_pos,
                ctx.mesh_to_world,
            )
        });
        if !self.pending && self.update(id, &mut ctx).is_none() {
            return;
        }
        let accepted_mesh = engine_mover::RootMotionDelta {
            translation: s.state.orientation
                * (self.job.mount.inverse()
                    * (s.state.orientation.inverse() * s.report.accepted.translation)),
            yaw_delta: s.report.accepted.yaw_delta,
        };
        let committed =
            self.job
                .stack
                .evaluate_step(id, &ctx, self.job.actor, self.job.rig, accepted_mesh);
        debug_assert!(committed);
        self.pending = false;
    }
}
