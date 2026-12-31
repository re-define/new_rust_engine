use super::*;
mod animation;
mod job;
pub(super) use animation::{Driver, FixedJob};
use job::build_physics_anim_feedback;
pub(super) use job::collect_simulation;

fn targets(dst: &mut Vec<WarpTarget>, controller: &AgentController) -> std::ops::Range<usize> {
    let first = dst.len();
    dst.extend_from_slice(&controller.warp_targets);
    first..dst.len()
}

#[derive(Clone, Copy)]
struct DisplayPose {
    pos: DVec3,
    facing: Quat,
    mesh_rot: Quat,
}

struct CommitView {
    camera_pos: DVec3,
    projected_scale: f32,
    reduced_rate_m: f32,
    alpha: f32,
    selected_entity: Option<EntityId>,
}

struct ActorVisual {
    id: EntityId,
    display: DisplayPose,
    prev_interval: f32,
    policy: crate::AgentPolicy,
}

fn cold_actor_input(
    index: usize,
    skeleton: AssetId,
    display: DisplayPose,
    mover_active: bool,
    grounded: bool,
) -> ActorInput {
    ActorInput {
        index,
        skeleton,
        position: display.pos,
        rotation: display.facing,
        mesh_rotation: display.mesh_rot,
        cold: true,
        mover_active,
        clip: None,
        prediction: TrajectoryPrediction::default(),
        targets: 0..0,
        interval: 0.,
        reset: true,
        physics: PhysicsAnimFeedback {
            grounded,
            ..Default::default()
        },
    }
}

fn build_active_actor_input(
    warps: &mut Vec<WarpTarget>,
    view: &CommitView,
    actor: ActorVisual,
    mover: &MoverComponent,
    controller: &AgentController,
    res: &mut MovementResult,
) -> ActorInput {
    let simulated = res.fixed_targets.is_some();
    let warp_range = res
        .fixed_targets
        .take()
        .unwrap_or_else(|| targets(warps, controller));
    let physics = build_physics_anim_feedback(
        mover,
        res.active,
        view.alpha,
        (actor.display.pos, actor.display.mesh_rot),
        res.ground_offset,
        (res.impact_now, res.impact_end),
    );
    // The animation worker handles transitions and hit/landing deadlines.
    let critical = simulated
        || view.selected_entity == Some(actor.id)
        || !controller.warp_targets.is_empty()
        || !mover.state.grounded
        || mover.sliding()
        || physics.motion.is_some()
        || mover.state.dashing
        || res.impact_now > 2.0;
    let distance = mover.state.position.distance(view.camera_pos) as f32;
    let projected = view.projected_scale / distance.max(0.1);
    let interval = actor.policy.interval(
        pose_interval(
            projected,
            distance,
            view.reduced_rate_m,
            critical,
            actor.prev_interval,
        ),
        critical,
    );
    ActorInput {
        index: res.npc_idx,
        position: actor.display.pos,
        rotation: actor.display.facing,
        mesh_rotation: actor.display.mesh_rot,
        clip: res.motion.clip,
        cold: !res.systems.animation,
        mover_active: res.active,
        skeleton: res.skeleton,
        prediction: std::mem::take(&mut res.prediction),
        targets: warp_range,
        interval,
        reset: res.reset || res.pose_reset,
        physics,
    }
}

impl MovementResult {
    /// Keep the query body and subsequent simulation target in the same
    /// coordinate system. Mover stores feet, physics stores capsule centers.
    fn publish_body(&mut self, dst: &mut PhysicsInputBuffer, id: EntityId, mover: &MoverComponent) {
        if !self.systems.physics {
            return;
        }
        let center = mover.state.position + mover.body_offset();
        let teleport = self.motion.teleport.is_some();
        if teleport {
            dst.teleports.push((id, center));
        }
        if teleport || mover.events.slide_started || mover.events.slide_ended {
            dst.shape_changes.push((
                id,
                engine_physics::PhysicsShape::capsule_y(
                    mover.current_half_height(),
                    mover.capsule_radius,
                ),
            ));
        }
        dst.pose_targets.push((id, center, mover.state.orientation));
        dst.impulses.append(&mut self.reactions);
    }
}

impl SimRuntime {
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
        // Movement, AI and pose evaluation share the input frame but use separate activation bands.
        self.animation.rigs.invalidate_changed(&self.assets);
        self.animation.events.clear();
        self.animation.inputs.clear();
        self.animation.warps.clear();
        let queries = self
            .world
            .resource::<SceneQueries>()
            .ok_or_else(|| anyhow::anyhow!("missing SceneQueries"))?;
        let phys_query = Arc::clone(&queries.spatial);
        let fixed_count = self.gather_movement_work();
        self.dispatch_mover_jobs(phys_query.view(), frame.ctx.time, fixed_count)?;
        frame.active = self.commit_movement_results(frame);
        Ok(())
    }

    fn gather_movement_work(&mut self) -> usize {
        let anim = &mut self.animation;
        let feedback = self.world.resource::<PhysicsFeedback>().unwrap();
        let feedback_steps = feedback.stamp().map_or(0, |s| s.steps.count);
        let mut fixed_count = 0;
        anim.movement.clear();
        anim.selection.clear();
        let roster = self
            .world
            .resource::<simulation::AgentRoster>()
            .map_or(&[][..], |r| r.ids());
        self.agents.collect_late_teleports(&self.world, roster);
        let mut activity = self.world.column_reader::<AgentActivity>();
        let mut movers = self.world.column_reader::<MoverComponent>();
        let mut skeletons = self
            .world
            .column_reader::<engine_world::SkeletonComponent>();
        let mut poses = self.world.column_reader::<UafInstance>();
        for &npc_idx in self.agents.work.iter().chain(&self.agents.sync_only) {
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
                && !mover.has_pending_teleport()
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
                    .map(|c| targets(&mut anim.warps, c))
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
        fixed_count
    }

    fn dispatch_mover_jobs(
        &mut self,
        query: QueryView<'_>,
        time: FrameTime,
        fixed_count: usize,
    ) -> Result<()> {
        let player = self
            .world
            .resource::<crate::SceneControls>()
            .map(|c| (c.actor, c.sample()));
        let anim = &mut self.animation;
        let locomotion = &self.locomotion_sets;
        // Only opted-in rows need a mutable third column and pose scratch.
        // Collect these separately so every ordinary controller stays compact.
        let bank_for = |skeleton| locomotion.get(&skeleton).map(|s| s.0.as_ref());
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
                            stack: locomotion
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
        NpcMoverSystem::run(&self.workers, &mut jobs, query, time, player);
        anim.fixed_evaluations = if fixed_count == 0 {
            0
        } else {
            collect_simulation(&jobs, &mut anim.events)
        };
        Ok(())
    }

    fn commit_movement_results(&mut self, frame: &mut Frame<'_>) -> u32 {
        let camera = frame.camera;
        let phys_in = &mut frame.physics;
        let view = CommitView {
            camera_pos: camera.world_pos,
            projected_scale: camera.height as f32 / (0.5 * camera.fov_y_rad).tan(),
            reduced_rate_m: self.simulation().animation.reduced_rate_m,
            alpha: frame.ctx.time.steps.alpha,
            selected_entity: frame.selected_entity,
        };
        let roster = simulation::AgentRoster::snapshot(&self.world);
        let anim = &mut self.animation;
        let mut active_npc_count = 0_u32;

        for mut res in anim.movement.drain(..) {
            let id = roster.ids()[res.npc_idx];
            let Some(mover) = self.world.component::<MoverComponent>(id) else {
                continue;
            };
            let Some(controller) = self.world.component::<AgentController>(id) else {
                continue;
            };
            let pos = mover.state.position;
            let rot = mover.state.orientation;
            let visual_rot = rot * controller.mesh_root_rot;
            let mut display = DisplayPose {
                pos,
                facing: rot,
                mesh_rot: visual_rot,
            };
            active_npc_count += u32::from(res.active);
            let teleported = res.motion.teleport.is_some();
            if res.active || teleported {
                anim.children.clear();
                anim.children.extend(self.world.children(id));
                if teleported {
                    // Invalidate reprojection of the whole character before extraction.
                    for entity in std::iter::once(id).chain(anim.children.iter().copied()) {
                        self.extraction_cache.invalidate_motion(entity);
                    }
                } else if let Some((p, q)) = mover.display_pose(view.alpha) {
                    // Rebuild the transient display overrides even when paused.
                    display = DisplayPose {
                        pos: p,
                        facing: q,
                        mesh_rot: q * controller.mesh_root_rot,
                    };
                    let pose = (display.pos, display.mesh_rot);
                    self.extraction_cache.display.insert(id, pose);
                    for &child in &anim.children {
                        self.extraction_cache.display.insert(child, pose);
                    }
                }
            }
            let (cold, prev_interval) = self
                .world
                .component::<UafInstance>(id)
                .map_or((false, 0.0), |a| {
                    (a.palette.is_empty(), a.cadence_interval())
                });
            let skip_simulation =
                !res.active && (!res.systems.animation || cold) || frame.ctx.dt() == 0.;
            if skip_simulation {
                if cold {
                    anim.inputs.push(cold_actor_input(
                        res.npc_idx,
                        res.skeleton,
                        display,
                        res.active,
                        mover.state.grounded,
                    ));
                }
                if !teleported {
                    // Activation runs even while paused. Its one-frame resume
                    // flag can expire before the next display job is built.
                    if !cold
                        && res.systems.animation
                        && (res.pose_reset || res.reset)
                        && let Some(actor) = self.world.component_mut::<UafInstance>(id)
                    {
                        actor.defer_display_reset();
                    }
                    continue;
                }
            }
            if !skip_simulation && (res.systems.animation || cold) {
                let policy = self
                    .world
                    .component::<crate::AgentPolicy>(id)
                    .copied()
                    .unwrap_or_default();
                let input = build_active_actor_input(
                    &mut anim.warps,
                    &view,
                    ActorVisual {
                        id,
                        display,
                        prev_interval,
                        policy,
                    },
                    mover,
                    controller,
                    &mut res,
                );
                if input.interval > 0. {
                    self.agents.reduced();
                }
                anim.inputs.push(input);
            }
            if res.active || teleported {
                res.publish_body(phys_in, id, mover);
                // A frozen actor has no worker to consume this frame's reset flag.
                if teleported && (skip_simulation || !res.systems.animation) {
                    if let Some(uaf) = self.world.component_mut::<UafInstance>(id) {
                        uaf.reset_frozen_history();
                    }
                    // Cold actors still publish their first bone targets in PrePhysics.
                    if !cold && let Some(state) = anim.physical.get_mut(&id) {
                        state.teleport_frozen(&mut self.world, pos, phys_in, |bone| {
                            self.extraction_cache.invalidate_motion(bone);
                        });
                    }
                }
                self.world.set_world_transform(id, pos, visual_rot, None);
                for &child in &anim.children {
                    self.world.set_world_transform(child, pos, visual_rot, None);
                }
            }
        }

        active_npc_count
    }
}
