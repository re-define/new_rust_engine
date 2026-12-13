use super::*;

impl EngineRuntime {
    pub(super) fn refresh_agents(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        self.agents
            .refresh(&mut self.world, &mut self.npcs, frame.ctx.simulation_origin);
        self.agents
            .tick_background(&mut self.npcs, self.elapsed_s, frame.ctx.dt);
        Ok(())
    }
    pub(super) fn move_agents(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt;
        let phys_in = &mut frame.physics;
        let anim = &mut self.animation;
        // Controllers and pose jobs consume the same activity decision as physics.
        anim.inputs.clear();
        anim.warps.clear();
        anim.previous.clear();
        anim.current.clear();
        if self.assets.revision() != anim.revision {
            let (revision, delta) = self.assets.changes_since(anim.revision);
            match delta {
                Some(changes) => {
                    for change in changes {
                        if let Some(rig) = change.cast::<SkeletonAsset>() {
                            anim.rigs.remove(&rig.id);
                        }
                    }
                }
                None => anim.rigs.clear(),
            }
            anim.revision = revision;
        }
        let projected_scale = camera.height as f32 / (0.5 * camera.fov_y_rad).tan();
        let queries = self
            .world
            .resource::<SceneQueries>()
            .ok_or_else(|| anyhow::anyhow!("missing SceneQueries"))?;
        let phys_query = queries.spatial();
        let t_now = self.elapsed_s;
        let mut active_npc_count = 0_u32;
        let mut controllers = Vec::with_capacity(self.agents.work.len());
        for (npc_idx, npc) in
            simulation::selected_mut(&mut self.npcs, self.agents.work.iter().copied())
        {
            let Some(activity) = self.world.component::<AgentActivity>(npc.entity) else {
                continue;
            };
            let ready = activity.active
                && phys_query.is_some()
                && self
                    .bodies
                    .query_ready(&self.world, npc.mover.state.position, activity.support);
            if !ready && !npc.uaf.palette.is_empty() {
                continue;
            }
            let skeleton = self
                .world
                .component::<engine_world::SkeletonComponent>(npc.entity)
                .map(|s| s.0)
                .filter(|id| id.is_valid())
                .or_else(|| self.shared_skeleton.map(|s| s.id))
                .unwrap_or(AssetId::INVALID);
            let bank = self
                .locomotion_sets
                .get(&skeleton)
                .map(|s| &s.0)
                .or(self.motion_bank.as_ref());
            if let Some(bank) = bank
                && skeleton.is_valid()
                && anim
                    .rigs
                    .get(&skeleton)
                    .is_none_or(|rig| !Arc::ptr_eq(&rig.bank, bank))
                && let Some(asset) = self.assets.get(AssetHandle::<SkeletonAsset>::new(skeleton))
            {
                anim.rigs.insert(
                    skeleton,
                    RigBinding {
                        binding: SkeletonBankBinding::build(&asset, bank),
                        bank: Arc::clone(bank),
                        skeleton: asset,
                    },
                );
            }
            controllers.push(ControllerJob {
                npc_idx,
                skeleton,
                active: ready,
                reset: activity.resumed,
                bank: bank.map(Arc::as_ref),
                prediction: TrajectoryPrediction::default(),
                impact_now: queries.impact(npc.entity),
                npc,
                motion: AgentMotion::default(),
                ground_offset: 0.,
            });
        }
        NpcMoverSystem::run(&self.workers, &mut controllers, phys_query, t_now, dt);
        // Apply outputs on the game thread in scene order, including warp anchors.
        for ControllerJob {
            npc_idx,
            skeleton,
            active,
            reset,
            npc,
            motion,
            prediction,
            impact_now,
            ground_offset,
            ..
        } in controllers
        {
            if !active {
                if let Some(rig) = anim.rigs.get(&skeleton) {
                    // Cold display poses must start on a valid clip. A free KD
                    // search here would blend from an uninitialized rest pose.
                    if npc.uaf.desired_clip_range.is_none() {
                        npc.uaf.desired_clip_range = rig.bank.sample_range_by_prefix("idle");
                    }
                    anim.inputs.push(ActorInput {
                        index: npc_idx,
                        skeleton,
                        prediction: TrajectoryPrediction::default(),
                        targets: 0..0,
                        interval: 0.,
                        reset: true,
                        physics: PhysicsAnimFeedback {
                            grounded: npc.mover.state.grounded,
                            ..Default::default()
                        },
                    });
                }
                continue;
            }
            active_npc_count += 1;
            if let Some(feet) = motion.teleport {
                // A discontinuity invalidates reprojection on the entire character.
                self.prev_world_models.remove(&npc.entity);
                for child in self.world.children(npc.entity) {
                    self.prev_world_models.remove(&child);
                }
                phys_in
                    .teleports
                    .push((npc.entity, feet + npc.mover.body_offset()));
            }
            let pos = npc.mover.state.position;
            let rot = npc.mover.state.orientation;
            let visual_rot = rot * npc.mesh_root_rot;
            self.world
                .set_world_transform(npc.entity, pos, visual_rot, None);
            let display = npc
                .mover
                .display_pose()
                .map(|(p, q)| (p, q * npc.mesh_root_rot));
            if let Some(pose) = display {
                self.extraction_cache.display.insert(npc.entity, pose);
            }
            anim.children.clear();
            anim.children.extend(self.world.children(npc.entity));
            for &child in &anim.children {
                if let Some(pose) = display {
                    self.extraction_cache.display.insert(child, pose);
                }
                self.world.set_world_transform(child, pos, visual_rot, None);
            }
            phys_in
                .kinematic_targets
                .push((npc.entity, pos + npc.mover.body_offset(), rot));

            let first = anim.warps.len();
            anim.warps.extend_from_slice(&npc.warp_targets);
            for wt in &mut anim.warps[first..] {
                if let Some(anchor) = wt.anchor_entity
                    && let Some(anchor_pos) = self.world.world_position(anchor)
                {
                    wt.world_pos = anchor_pos;
                }
            }
            let physics = PhysicsAnimFeedback {
                grounded: npc.mover.state.grounded,
                velocity: npc.mover.state.velocity,
                landed: npc.mover.events.landed,
                landing_speed: npc.mover.events.landing_speed,
                jumps: npc.mover.state.jumps,
                jump_speed: npc.mover.jump_speed,
                vault_phase: npc
                    .mover
                    .state
                    .vault
                    .map(|_| (npc.mover.state.mode_time / npc.mover.vault_duration()).min(1.)),
                vault_contact: npc.mover.state.vault.map(|path| {
                    let inverse = visual_rot.inverse();
                    engine_uaf::traits::VaultContact {
                        point: inverse * (path.support - pos).as_vec3(),
                        up: inverse * Vec3::Y,
                        forward: inverse
                            * (path.end - path.start)
                                .as_vec3()
                                .with_y(0.)
                                .normalize_or_zero(),
                    }
                }),
                ground_height_offset: ground_offset,
                impact_impulse: impact_now,
            };
            // The animation worker handles transitions and hit/landing deadlines.
            let critical = self.selected_entity == Some(npc.entity)
                || !npc.warp_targets.is_empty()
                || !npc.mover.state.grounded
                || impact_now > 2.0
                || npc.uaf.last_root_motion.ignore_obstacles;
            let projected = projected_scale / pos.distance(camera.world_pos).max(0.1) as f32;
            let interval = self
                .world
                .component::<crate::AgentPolicy>(npc.entity)
                .copied()
                .unwrap_or_default()
                .interval(pose_interval(projected, critical), critical);
            if interval > 0. {
                self.agents.reduced();
            }
            anim.inputs.push(ActorInput {
                index: npc_idx,
                skeleton,
                prediction,
                targets: first..anim.warps.len(),
                interval,
                reset,
                physics,
            });
        }

        frame.active = active_npc_count;
        Ok(())
    }
}
