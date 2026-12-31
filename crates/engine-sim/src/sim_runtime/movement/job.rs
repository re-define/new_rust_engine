//! Per-agent movement job execution, fixed-step UAF simulation collection, and physics feedback packing.

use super::*;
use engine_physics::PhysicsSceneQuery;

impl<'a> ControllerJob<'a> {
    pub(super) fn new(
        mover: &'a mut MoverComponent,
        controller: &'a mut AgentController,
        bank: Option<&'a MotionBank>,
        output: &'a mut MovementResult,
    ) -> Self {
        Self {
            mover,
            behavior: controller.behavior.as_mut(),
            smoothed_ground_offset: &mut controller.smoothed_ground_offset,
            motion_bank: bank,
            output,
            fixed: None,
        }
    }

    fn commit_teleport(&mut self) {
        let job = &mut *self.output;
        job.motion.teleport = self.mover.take_teleport();
        job.reset = true;
        *self.smoothed_ground_offset = 0.0;
        if let Some(fixed) = &mut self.fixed {
            fixed.actor.begin_simulation_frame(1., true);
        }
    }

    pub(in crate::sim_runtime) fn run(
        &mut self,
        query: QueryView<'_>,
        time: FrameTime,
        player: Option<(EntityId, crate::PlayerInput)>,
    ) {
        // An ECS system can teleport between steps. Consume before a reset
        // clears the frame and before either inactive or paused early return.
        if self.mover.has_pending_teleport() {
            self.commit_teleport();
            return;
        }
        let job = &mut *self.output;
        if let Some(fixed) = &mut self.fixed {
            fixed
                .actor
                .begin_simulation_frame(time.steps.alpha, job.reset || time.resets_history());
            if job.active {
                fixed
                    .actor
                    .buffer_simulation_impact(job.impact_now, job.impact_end);
            }
        }
        if job.reset {
            self.mover.reset_frame();
            *self.smoothed_ground_offset = 0.0;
        }
        if !job.active {
            return;
        }
        let mover = &mut *self.mover;
        if time.input.dt() == 0. {
            mover.clear_step_events();
            return;
        }
        let player_input = player
            .filter(|(actor, _)| *actor == mover.entity)
            .map(|(_, p)| p);
        if job.systems.ai || player_input.is_some() {
            job.motion = self.behavior.update(AgentUpdate {
                mover,
                motion_graph: self.motion_bank.map(|b| b.graph.evaluation()),
                query: Some(&query),
                time,
                impact: job.impact_now,
                player: player_input,
            });
        }
        if let Some(feet) = job.motion.teleport {
            mover.teleport(feet);
            self.commit_teleport();
            // Never integrate against the old query area while the new cell loads.
            return;
        }
        if let Some((walk, run)) = job.motion.speeds {
            mover.set_speeds(walk, run);
        }
        if let Some(dash) = job.motion.dash.take() {
            mover.queue_layered_move(Box::new(dash));
        }
        let mut graph = self
            .fixed
            .as_deref_mut()
            .zip(self.motion_bank)
            .map(|(fixed, bank)| Driver {
                job: fixed,
                bank,
                behavior: &mut *self.behavior,
                hint: job.motion.clip,
                jump_speed: mover.jump_speed,
                pending: false,
            });
        job.prediction = mover.simulate(
            &job.motion.input,
            Some(&query),
            time.steps,
            engine_mover::MotionSources {
                traversal: self
                    .motion_bank
                    .map(|b| &b.graph as &dyn engine_mover::TraversalMotion),
                actions: self
                    .motion_bank
                    .map(|b| b as &dyn engine_mover::MotionProgram),
                graph: graph
                    .as_mut()
                    .map(|s| s as &mut dyn engine_mover::StepGraph),
            },
        );
        job.reactions.clear();
        job.reactions.extend(mover.drain_reactions());
        let pos = mover.state.position;
        let floor_filter =
            engine_physics::QueryFilter::ignoring(Some(mover.entity)).walkable_only();
        let target_offset = mover
            .state
            .grounded
            .then(|| query.support_filtered(pos, 0.28, 0.35, floor_filter))
            .flatten()
            .map_or(0., |h| {
                let raw = (h.point.y - pos.y).clamp(-0.35, 0.35) as f32;
                // When the capsule is elevated onto a step edge while its center still overhangs
                // the lower tread, attenuate downward hip shift so the mesh never sinks into stairs.
                if raw < -0.01 {
                    (raw * 0.35).max(-0.08)
                } else {
                    raw
                }
            });
        if !mover.state.grounded {
            *self.smoothed_ground_offset = 0.0;
        } else {
            let dt = (time.input.game_s() as f32).clamp(0.0, 0.1);
            let blend = 1.0 - (-dt * 12.0).exp();
            let next = *self.smoothed_ground_offset
                + (target_offset - *self.smoothed_ground_offset) * blend;
            *self.smoothed_ground_offset = if (next - target_offset).abs() < 1e-4 {
                target_offset
            } else {
                next
            };
        }
        job.ground_offset = *self.smoothed_ground_offset;
    }
}

// Collect at the simulation boundary. Some rows have no display job and
// a visible actor can be presented more than once without advancing.
pub(in crate::sim_runtime) fn collect_simulation(
    jobs: &[ControllerJob<'_>],
    events: &mut Vec<(EntityId, engine_uaf::AnimationNotify)>,
) -> usize {
    let mut evaluations = 0;
    for fixed in jobs.iter().filter_map(|job| job.fixed.as_ref()) {
        let actor = &fixed.actor;
        if let Some(state) = actor.simulation() {
            evaluations += state.steps_this_frame();
            events.extend(actor.notifies().iter().cloned().map(|e| (actor.entity, e)));
        }
    }
    evaluations
}

pub(super) fn build_physics_anim_feedback(
    mover: &MoverComponent,
    active: bool,
    alpha: f32,
    display: (DVec3, Quat),
    ground_offset: f32,
    impacts: (f32, Option<f32>),
) -> PhysicsAnimFeedback {
    let (display_pos, display_rot) = display;
    PhysicsAnimFeedback {
        grounded: mover.state.grounded,
        velocity: if active {
            mover.state.velocity
        } else {
            Vec3::ZERO
        },
        landed: active && mover.events.landed,
        landing_speed: mover.events.landing_speed,
        jumps: mover.state.jumps,
        jump_speed: mover.jump_speed,
        slide_phase: mover.slide_phase(),
        dashing: mover.state.dashing,
        traversal: mover.state.traversal.as_ref().map(|path| {
            let interp_time = if mover.state.mode_time >= engine_core::time::FIXED_DT {
                (mover.state.mode_time - engine_core::time::FIXED_DT * (1.0 - alpha.clamp(0., 1.)))
                    .clamp(0.0, path.duration_s)
            } else {
                mover.state.mode_time
            };
            engine_uaf::TraversalPose::new(path, interp_time, display_pos, display_rot)
        }),
        ground_height_offset: ground_offset,
        motion: if active {
            mover.display_motion(alpha)
        } else {
            None
        },
        motion_root: if active {
            mover.events.motion_root
        } else {
            None
        },
        traversal_root: if active {
            mover.events.traversal_root
        } else {
            Default::default()
        },
        impact_impulse: impacts.0,
        impact_end: impacts.1,
    }
}
