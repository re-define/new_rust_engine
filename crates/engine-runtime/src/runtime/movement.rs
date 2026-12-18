use super::*;

impl EngineRuntime {
    pub(super) fn refresh_agents(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        self.bodies
            .refresh_activity(&mut self.world, frame.ctx.simulation_origin);
        self.agents.refresh(
            &mut self.world,
            &mut self.agent_ids,
            frame.ctx.simulation_origin,
        );
        self.agents.tick_background(
            &mut self.world,
            &self.agent_ids,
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
        anim.inputs.clear();
        anim.warps.clear();
        anim.previous.clear();
        anim.current.clear();
        let projected_scale = camera.height as f32 / (0.5 * camera.fov_y_rad).tan();
        let queries = self
            .world
            .resource::<SceneQueries>()
            .ok_or_else(|| anyhow::anyhow!("missing SceneQueries"))?;
        let phys_query = Arc::clone(&queries.spatial);
        let feedback = self.world.resource::<PhysicsFeedback>().unwrap();
        let feedback_steps = feedback.stamp().map_or(0, |s| s.steps.count);
        let mut active_npc_count = 0_u32;
        anim.movement.clear();
        anim.selection.clear();
        {
            let mut activity = self.world.column_reader::<AgentActivity>();
            let mut movers = self.world.column_reader::<MoverComponent>();
            let mut skeletons = self
                .world
                .column_reader::<engine_world::SkeletonComponent>();
            let mut poses = self.world.column_reader::<UafInstance>();
            for &npc_idx in &self.agents.work {
                let id = self.agent_ids[npc_idx];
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
                if !ready
                    && !activity.systems.animation
                    && poses(id).is_none_or(|a| !a.palette.is_empty())
                {
                    continue;
                }
                let skeleton = skeletons(id)
                    .map(|s| s.0)
                    .filter(|id| id.is_valid())
                    .or_else(|| self.shared_skeleton.map(|s| s.id))
                    .unwrap_or(AssetId::INVALID);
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
                });
            }
        }
        let player = self
            .world
            .resource::<crate::SceneControls>()
            .map(|c| (c.actor, c.sample()));
        let selected = self
            .world
            .select_pair_mut::<MoverComponent, AgentController>(&anim.selection)?;
        let mut jobs = Vec::with_capacity(selected.len());
        for (pair, output) in selected.into_iter().zip(&mut anim.movement) {
            if let Some((mover, controller)) = pair {
                jobs.push(ControllerJob {
                    mover,
                    behavior: controller.behavior.as_mut(),
                    motion_bank: self
                        .locomotion_sets
                        .get(&output.skeleton)
                        .map(|s| s.0.as_ref())
                        .or(self.motion_bank.as_deref()),
                    output,
                });
            }
        }
        NpcMoverSystem::run(
            &self.workers,
            &mut jobs,
            phys_query.view(),
            frame.ctx.time,
            player,
        );
        // Release mutable column borrows before applying transforms in scene order.
        drop(jobs);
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
        } in anim.movement.drain(..)
        {
            let id = self.agent_ids[npc_idx];
            let Some(mover) = self.world.component::<MoverComponent>(id) else {
                continue;
            };
            let Some(controller) = self.world.component::<AgentController>(id) else {
                continue;
            };
            let pos = mover.state.position;
            let rot = mover.state.orientation;
            let visual_rot = rot * controller.mesh_root_rot;
            if active {
                active_npc_count += 1;
                anim.children.clear();
                anim.children.extend(self.world.children(id));
                // Rebuild display overrides even when paused. The cache is transient.
                if let Some((p, q)) = mover.display_pose(frame.ctx.time.steps.alpha) {
                    let pose = (p, q * controller.mesh_root_rot);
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
                    position: pos,
                    rotation: rot,
                    mesh_rotation: visual_rot,
                    cold: true,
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
                let first = anim.warps.len();
                anim.warps.extend_from_slice(&controller.warp_targets);
                for wt in &mut anim.warps[first..] {
                    if let Some(anchor) = wt.anchor_entity
                        && let Some(anchor_pos) = self.world.world_position(anchor)
                    {
                        wt.world_pos = anchor_pos;
                    }
                }
                let (display_pos, display_rot) = self
                    .extraction_cache
                    .display
                    .get(&id)
                    .copied()
                    .unwrap_or((pos, visual_rot));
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
                        engine_uaf::TraversalPose::new(
                            path,
                            mover.state.mode_time,
                            display_pos,
                            display_rot,
                        )
                    }),
                    ground_height_offset: ground_offset,
                    motion: if active {
                        mover.display_motion(frame.ctx.time.steps.alpha)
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
                let critical = self.selected_entity == Some(id)
                    || !controller.warp_targets.is_empty()
                    || !mover.state.grounded
                    || mover.sliding()
                    || physics.motion.is_some()
                    || mover.state.dashing
                    || impact_now > 2.0;
                let projected = projected_scale / pos.distance(camera.world_pos).max(0.1) as f32;
                let interval = self
                    .world
                    .component::<crate::AgentPolicy>(id)
                    .copied()
                    .unwrap_or_default()
                    .interval(pose_interval(projected, critical), critical);
                if interval > 0. {
                    self.agents.reduced();
                }
                anim.inputs.push(ActorInput {
                    index: npc_idx,
                    position: pos,
                    rotation: rot,
                    mesh_rotation: display_rot,
                    clip: motion.clip,
                    cold: !systems.animation,
                    skeleton,
                    prediction,
                    targets: first..anim.warps.len(),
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
                }
            }
        }

        frame.active = active_npc_count;
        Ok(())
    }
}
