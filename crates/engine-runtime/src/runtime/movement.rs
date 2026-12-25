use super::*;
use engine_physics::PhysicsSceneQuery;
mod animation;
pub use animation::AgentGraphStep;
pub(super) use animation::{Driver, FixedJob};

impl<'a> ControllerJob<'a> {
    fn new(
        mover: &'a mut MoverComponent,
        controller: &'a mut AgentController,
        bank: Option<&'a MotionBank>,
        output: &'a mut MovementResult,
    ) -> Self {
        Self {
            mover,
            behavior: controller.behavior.as_mut(),
            motion_bank: bank,
            output,
            fixed: None,
        }
    }

    pub(super) fn run(
        &mut self,
        query: QueryView<'_>,
        time: FrameTime,
        player: Option<(EntityId, crate::PlayerInput)>,
    ) {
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
            if let Some(fixed) = &mut self.fixed {
                fixed.actor.begin_simulation_frame(1., true);
            }
            // The new cell may not be resident until the next streaming
            // commit. Never integrate gravity against the old query area.
            job.reset = true;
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
        job.ground_offset = mover
            .state
            .grounded
            .then(|| query.support(pos, 0.28, 0.35, mover.entity))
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
    }
}

// Collect at the simulation boundary. Some rows have no display job and
// a visible actor can be presented more than once without advancing.
fn collect_simulation(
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

fn targets(
    world: &World,
    dst: &mut Vec<WarpTarget>,
    controller: &AgentController,
) -> std::ops::Range<usize> {
    let first = dst.len();
    dst.extend_from_slice(&controller.warp_targets);
    for wt in &mut dst[first..] {
        if let Some(anchor) = wt.anchor_entity
            && let Some(position) = world.world_position(anchor)
        {
            wt.world_pos = position;
        }
    }
    first..dst.len()
}

impl EngineRuntime {
    pub(super) fn refresh_agents(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        // Authoritative activation bands live directly in `World` resources (single source of
        // truth with automatic resource change-tick invalidation).
        let sim = self.simulation();
        // Each simulation domain independently consumes `ResidencyEvent` and
        // `PhysicsActivityEvent` through its own non-destructive `MessageCursor`.
        self.bodies
            .refresh_activity(&mut self.world, frame.ctx.simulation_origin, &sim.physics);
        self.agents
            .refresh(&mut self.world, frame.ctx.simulation_origin, &sim);
        self.agents.tick_background(
            &mut self.world,
            frame.ctx.time.game_end_s as f32,
            frame.ctx.dt(),
        );
        Ok(())
    }
    pub(super) fn move_agents(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let phys_in = &mut frame.physics;
        let anim = &mut self.animation;
        // Movement, AI and pose evaluation share the input frame but use separate activation bands.
        anim.rigs.invalidate_changed(&self.assets);
        anim.events.clear();
        anim.inputs.clear();
        anim.warps.clear();
        let projected_scale = camera.height as f32 / (0.5 * camera.fov_y_rad).tan();
        let queries = self
            .world
            .resource::<SceneQueries>()
            .ok_or_else(|| anyhow::anyhow!("missing SceneQueries"))?;
        let phys_query = Arc::clone(&queries.spatial);
        let feedback = self.world.resource::<PhysicsFeedback>().unwrap();
        let feedback_steps = feedback.stamp().map_or(0, |s| s.steps.count);
        let mut active_npc_count = 0_u32;
        let mut fixed_count = 0;
        anim.movement.clear();
        anim.selection.clear();
        {
            let roster = self
                .world
                .resource::<simulation::AgentRoster>()
                .map_or(&[][..], |r| r.0.as_slice());
            let mut activity = self.world.column_reader::<AgentActivity>();
            let mut movers = self.world.column_reader::<MoverComponent>();
            let mut skeletons = self
                .world
                .column_reader::<engine_world::SkeletonComponent>();
            let mut poses = self.world.column_reader::<UafInstance>();
            for &npc_idx in &self.agents.work {
                let id = roster[npc_idx];
                let Some(activity) = activity(id) else {
                    continue;
                };
                let Some(mover) = movers(id) else {
                    continue;
                };
                let ready = activity.systems.mover
                    && self
                        .bodies
                        .query_ready(&self.world, mover.state.position, activity.support);
                let pose = poses(id);
                if !ready
                    && !activity.systems.animation
                    && pose.is_none_or(|a| !a.palette.is_empty())
                {
                    continue;
                }
                let skeleton = skeletons(id)
                    .map(|s| s.0)
                    .filter(|id| id.is_valid())
                    .unwrap_or(AssetId::INVALID);
                let fixed_targets = if pose.is_some_and(|p| p.simulation().is_some()) {
                    fixed_count += 1;
                    let bank = self.locomotion_sets.get(&skeleton).map(|s| &s.0);
                    anim.rigs.ensure(&self.assets, skeleton, bank);
                    self.world
                        .component::<AgentController>(id)
                        .map(|c| targets(&self.world, &mut anim.warps, c))
                } else {
                    None
                };
                let impacts = feedback.samples(id);
                anim.selection.push(id);
                anim.movement.push(MovementResult {
                    npc_idx,
                    skeleton,
                    active: ready,
                    systems: activity.systems,
                    pose_reset: activity.pose_resumed,
                    reset: activity.resumed,
                    prediction: TrajectoryPrediction::default(),
                    impact_now: impacts.peak(),
                    impact_end: impacts.last(feedback_steps),
                    motion: AgentMotion::default(),
                    ground_offset: 0.,
                    fixed_targets,
                    reactions: Vec::new(),
                });
            }
        }
        let player = self
            .world
            .resource::<crate::SceneControls>()
            .map(|c| (c.actor, c.sample()));
        // Only opted-in rows need a mutable third column and pose scratch.
        // Collect these separately so every ordinary controller stays compact.
        let bank_for = |skeleton| self.locomotion_sets.get(&skeleton).map(|s| s.0.as_ref());
        let mut fixed_jobs = Vec::with_capacity(fixed_count);
        let mut jobs = Vec::with_capacity(anim.selection.len());
        if fixed_count == 0 {
            let selected = self
                .world
                .select_pair_mut::<MoverComponent, AgentController>(&anim.selection)?;
            for (pair, output) in selected.into_iter().zip(&mut anim.movement) {
                if let Some((mover, controller)) = pair {
                    jobs.push(ControllerJob::new(
                        mover,
                        controller,
                        bank_for(output.skeleton),
                        output,
                    ));
                }
            }
        } else {
            let selected = self
                .world
                .select_pair_with_mut::<MoverComponent, AgentController, UafInstance>(
                    &anim.selection,
                    |p| p.simulation().is_some(),
                )?;
            for (row, output) in selected.into_iter().zip(&mut anim.movement) {
                let Some((mover, controller, actor)) = row else {
                    continue;
                };
                if let Some(actor) = actor {
                    fixed_jobs.push((
                        jobs.len(),
                        FixedJob {
                            actor,
                            rig: anim.rigs.entries.get(&output.skeleton).map(|rig| {
                                engine_uaf::StepRig {
                                    skeleton: &rig.skeleton,
                                    binding: &rig.binding,
                                }
                            }),
                            stack: self
                                .locomotion_sets
                                .get(&output.skeleton)
                                .map_or(&self.uaf_stack, |s| &s.1),
                            mount: controller.mesh_root_rot,
                            targets: &anim.warps[output.fixed_targets.clone().unwrap_or_default()],
                        },
                    ));
                }
                jobs.push(ControllerJob::new(
                    mover,
                    controller,
                    bank_for(output.skeleton),
                    output,
                ));
            }
            for (index, job) in &mut fixed_jobs {
                jobs[*index].fixed = Some(job);
            }
        }
        NpcMoverSystem::run(
            &self.workers,
            &mut jobs,
            phys_query.view(),
            frame.ctx.time,
            player,
        );
        anim.fixed_evaluations = if fixed_count == 0 {
            0
        } else {
            collect_simulation(&jobs, &mut anim.events)
        };
        // Release mutable column borrows before applying transforms in scene order.
        drop(jobs);
        let roster = self
            .world
            .remove_resource::<simulation::AgentRoster>()
            .unwrap_or_default();
        for MovementResult {
            npc_idx,
            skeleton,
            active,
            systems,
            pose_reset,
            reset,
            motion,
            prediction,
            impact_now,
            impact_end,
            ground_offset,
            fixed_targets,
            reactions,
        } in anim.movement.drain(..)
        {
            let id = roster.0[npc_idx];
            let Some(mover) = self.world.component::<MoverComponent>(id) else {
                continue;
            };
            let Some(controller) = self.world.component::<AgentController>(id) else {
                continue;
            };
            let pos = mover.state.position;
            let rot = mover.state.orientation;
            let visual_rot = rot * controller.mesh_root_rot;
            let mut display_pos = pos;
            let mut display_facing = rot;
            let mut display_rot = visual_rot;
            if active {
                active_npc_count += 1;
                anim.children.clear();
                anim.children.extend(self.world.children(id));
                // Rebuild display overrides even when paused. The cache is transient.
                if let Some((p, q)) = mover.display_pose(frame.ctx.time.steps.alpha) {
                    display_pos = p;
                    display_facing = q;
                    display_rot = q * controller.mesh_root_rot;
                    let pose = (display_pos, display_rot);
                    self.extraction_cache.display.insert(id, pose);
                    for &child in &anim.children {
                        self.extraction_cache.display.insert(child, pose);
                    }
                }
            }
            let cold = self
                .world
                .component::<UafInstance>(id)
                .is_some_and(|a| a.palette.is_empty());
            if !active && (!systems.animation || cold) || frame.ctx.dt() == 0. {
                if !cold {
                    continue;
                }
                anim.inputs.push(ActorInput {
                    index: npc_idx,
                    skeleton,
                    position: display_pos,
                    rotation: display_facing,
                    mesh_rotation: display_rot,
                    cold: true,
                    mover_active: active,
                    clip: None,
                    prediction: TrajectoryPrediction::default(),
                    targets: 0..0,
                    interval: 0.,
                    reset: true,
                    physics: PhysicsAnimFeedback {
                        grounded: mover.state.grounded,
                        ..Default::default()
                    },
                });
                continue;
            }
            if let Some(feet) = motion.teleport {
                // A discontinuity invalidates reprojection on the entire character.
                self.extraction_cache.invalidate_motion(id);
                for &child in &anim.children {
                    self.extraction_cache.invalidate_motion(child);
                }
                if systems.physics {
                    phys_in.teleports.push((id, feet + mover.body_offset()));
                }
            }
            let body_offset = mover.body_offset();
            if systems.physics
                && active
                && (mover.events.slide_started
                    || mover.events.slide_ended
                    || motion.teleport.is_some())
            {
                phys_in.shape_changes.push((
                    id,
                    engine_physics::PhysicsShape::capsule_y(
                        mover.current_half_height(),
                        mover.capsule_radius,
                    ),
                ));
            }

            if systems.animation || cold {
                let simulated = fixed_targets.is_some();
                let warp_range = fixed_targets
                    .unwrap_or_else(|| targets(&self.world, &mut anim.warps, controller));
                let alpha = frame.ctx.time.steps.alpha;
                let physics = PhysicsAnimFeedback {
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
                            (mover.state.mode_time
                                - engine_core::time::FIXED_DT * (1.0 - alpha.clamp(0., 1.)))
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
                    impact_impulse: impact_now,
                    impact_end,
                };
                // The animation worker handles transitions and hit/landing deadlines.
                let critical = simulated
                    || self.selected_entity == Some(id)
                    || !controller.warp_targets.is_empty()
                    || !mover.state.grounded
                    || mover.sliding()
                    || physics.motion.is_some()
                    || mover.state.dashing
                    || impact_now > 2.0;
                let prev_interval = self
                    .world
                    .component::<UafInstance>(id)
                    .map_or(0.0, |u| u.cadence_interval());
                let projected = projected_scale / pos.distance(camera.world_pos).max(0.1) as f32;
                let interval = self
                    .world
                    .component::<crate::AgentPolicy>(id)
                    .copied()
                    .unwrap_or_default()
                    .interval(pose_interval(projected, critical, prev_interval), critical);
                if interval > 0. {
                    self.agents.reduced();
                }
                anim.inputs.push(ActorInput {
                    index: npc_idx,
                    position: display_pos,
                    rotation: display_facing,
                    mesh_rotation: display_rot,
                    clip: motion.clip,
                    cold: !systems.animation,
                    mover_active: active,
                    skeleton,
                    prediction,
                    targets: warp_range,
                    interval,
                    reset: reset || pose_reset,
                    physics,
                });
            }
            if active {
                self.world.set_world_transform(id, pos, visual_rot, None);
                for &child in &anim.children {
                    self.world.set_world_transform(child, pos, visual_rot, None);
                }
                if systems.physics {
                    phys_in.pose_targets.push((id, pos + body_offset, rot));
                    phys_in.impulses.extend(reactions);
                }
            }
        }
        self.world.insert_resource(roster);

        frame.active = active_npc_count;
        Ok(())
    }
}
