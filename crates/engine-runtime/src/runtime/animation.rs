use super::*;

impl EngineRuntime {
    pub(super) fn evaluate_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt();
        let anim = &mut self.animation;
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

        anim.selection.clear();
        for input in &anim.inputs {
            let skeleton = input.skeleton;
            anim.selection.push(self.agent_ids[input.index]);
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
        }
        let palette_size = anim.palette_capacity;
        // Keep both foliage palettes at fixed offsets before character data.
        // Keep the actual wind pose, including the previous wind strength.
        let has_wind = self.world.has_foliage_entities()
            || self
                .world
                .resource::<engine_render_core::static_scene::StaticScene>()
                .is_some_and(|scene| scene.has_wind);
        let foliage = has_wind.then(|| {
            evaluate_foliage_wind_palettes(frame.ctx.time.game_end_s as f32, camera.wind_strength)
        });
        let foliage_size = foliage.as_ref().map_or(0, |m| m.len() * 2);
        let mut skin_matrices = self.extraction_cache.begin_frame(
            self.render_thread.take_buffers(),
            palette_size + foliage_size,
        );
        let (foliage_skin_base, prev_foliage_skin_base) = if let Some(curr) = foliage {
            let curr_len = curr.len() as u32;
            skin_matrices.extend_from_slice(&curr);
            let previous =
                if !frame.ctx.time.resets_history() && self.last_foliage_pose.len() == curr.len() {
                    &self.last_foliage_pose
                } else {
                    &curr
                };
            skin_matrices.extend_from_slice(previous);
            self.last_foliage_pose = curr;
            (Some(0), Some(curr_len))
        } else {
            self.last_foliage_pose.clear();
            (None, None)
        };

        // Copy the last displayed palettes directly into the immutable frame before
        // workers overwrite the actors' persistent palettes. Dormant actors need only one copy.
        let entity_prev_skin_slices = &mut anim.previous;
        let mut jobs = Vec::with_capacity(anim.inputs.len());
        let selected = self.world.select_mut::<UafInstance>(&anim.selection)?;
        for (input, instance) in anim.inputs.iter().zip(selected) {
            let Some(uaf) = instance else { continue };
            let entity = self.agent_ids[input.index];
            let Some(rig) = anim.rigs.get(&input.skeleton) else {
                continue;
            };
            let mut reset = input.reset;
            if input.reset || frame.ctx.time.resets_history() {
                uaf.history.clear();
            }
            if input.cold {
                if uaf.desired_clip_range.is_none() {
                    uaf.desired_clip_range = rig.bank.sample_range_by_prefix("idle");
                }
            } else {
                let v = input.physics.velocity;
                let speed = Vec3::new(v.x, 0., v.z).length();
                let (style, natural) = input
                    .clip
                    .unwrap_or_else(|| rig.bank.graph.locomotion(speed));
                let clip = rig.bank.sample_range_by_prefix(style);
                reset |= uaf.desired_clip_range != clip;
                uaf.desired_clip_range = clip;
                uaf.playback_speed = if style == "idle" {
                    1.
                } else {
                    (speed / natural.max(0.4)).clamp(0.70, 1.65)
                };
            }
            // Pose cadence resets on state/clip changes. The last displayed
            // palette is still the source of vertex motion on those frames.
            if !frame.ctx.time.resets_history()
                && !uaf.palette.is_empty()
                && uaf.palette.len() == rig.skeleton.joint_names.len()
            {
                let slice = (skin_matrices.len() as u32, uaf.palette.len() as u32);
                let previous = anim
                    .physical
                    .get(&entity)
                    .map(|p| p.previous.as_slice())
                    .filter(|p| p.len() == uaf.palette.len())
                    .unwrap_or(&uaf.palette);
                skin_matrices.extend_from_slice(previous);
                entity_prev_skin_slices.insert(entity, slice);
            }
            let stack = self
                .locomotion_sets
                .get(&input.skeleton)
                .map_or(&self.uaf_stack, |s| &s.1);
            jobs.push(PoseJob {
                instance: uaf,
                skeleton: &rig.skeleton,
                binding: &rig.binding,
                stack,
                interval: input.interval,
                reset,
                ctx: UafEvalContext {
                    dt,
                    world_pos: input.position,
                    world_rot: input.rotation,
                    mesh_to_world: input.mesh_rotation,
                    trajectory: input.prediction,
                    warp_targets: &anim.warps[input.targets.clone()],
                    physics: input.physics,
                    bank: &rig.bank,
                    leg_bone_lengths: rig.binding.leg_bone_lengths,
                },
            });
        }
        if anim.rigs.len() > 1 {
            jobs.sort_unstable_by_key(|job| job.skeleton as *const SkeletonAsset);
        }
        self.evaluated_poses = evaluate_pose_jobs(&self.workers, &mut jobs);
        // Worker order is by rig for locality. Make the public event order independent
        // of allocation addresses, worker count, and ECS row migration.
        anim.events.clear();
        for job in jobs {
            let actor = job.instance;
            anim.events
                .extend(actor.notifies().iter().cloned().map(|e| (actor.entity, e)));
        }
        anim.events
            .sort_by_key(|(actor, _)| (actor.index, actor.generation));
        let events = self
            .world
            .resource_mut::<AnimationEvents>()
            .expect("animation events resource");
        events.frame_id = frame.ctx.time.frame_id;
        std::mem::swap(&mut events.entries, &mut anim.events);
        frame.foliage = (foliage_skin_base, prev_foliage_skin_base);
        anim.palette_capacity = skin_matrices.len() - foliage_size;
        frame.skins = skin_matrices;
        Ok(())
    }
    pub(super) fn publish_poses(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        let phys_in = &mut frame.physics;
        let skin_matrices = &mut frame.skins;
        let entity_prev_skin_slices = &mut anim.previous;
        let entity_skin_slices = &mut anim.current;
        let before = skin_matrices.len();
        {
            let mut poses = self.world.column_reader::<UafInstance>();
            let mut inputs = anim.inputs.iter().peekable();
            for (index, &entity) in self.agent_ids.iter().enumerate() {
                let current = inputs.next_if(|a| a.index == index);
                let dormant = current.is_none();
                let Some(uaf) = poses(entity) else {
                    continue;
                };
                if uaf.palette.is_empty() {
                    continue;
                }
                let slice = (skin_matrices.len() as u32, uaf.palette.len() as u32);
                skin_matrices.extend_from_slice(&uaf.palette);
                if let Some(state) = anim.physical.get_mut(&entity) {
                    let palette = &mut skin_matrices[slice.0 as usize..];
                    if let Some(rig) = current.and_then(|input| anim.rigs.get(&input.skeleton)) {
                        state.apply(
                            &self.world,
                            &rig.skeleton,
                            palette,
                            phys_in,
                            crate::physical::PoseConstraints {
                                rig: rig.binding.full_body.as_ref(),
                                contacts: &uaf.contacts,
                                reset: current.is_some_and(|a| a.reset),
                            },
                        );
                    } else if state.previous.len() == palette.len() {
                        palette.copy_from_slice(&state.previous);
                    }
                }
                entity_skin_slices.insert(entity, slice);
                // Dormant poses did not change. A first evaluation or a changed
                // skeleton, however, has no compatible history for any of its parts.
                if dormant || frame.ctx.time.resets_history() {
                    entity_prev_skin_slices.insert(entity, slice);
                }
            }
        }
        anim.palette_capacity += skin_matrices.len() - before;
        if !anim.physical.is_empty() {
            // Only physical overrides can differ from the already recorded post-IK pose.
            for input in &anim.inputs {
                let entity = self.agent_ids[input.index];
                if anim.physical.contains_key(&entity)
                    && let Some(rig) = anim.rigs.get(&input.skeleton)
                    && rig.bank.graph.evaluation().history == engine_uaf::PoseStage::Published
                    && let Some(&(first, len)) = entity_skin_slices.get(&entity)
                    && let Some(inst) = self.world.component_mut::<UafInstance>(entity)
                {
                    inst.history.publish(
                        &rig.binding,
                        &skin_matrices[first as usize..(first + len) as usize],
                    );
                }
            }
            for &(id, pos, rot) in &phys_in.pose_targets {
                if self.world.component::<crate::BoneCollider>(id).is_some() {
                    self.world.set_world_transform(id, pos, rot, None);
                }
            }
        }
        Ok(())
    }
    pub(super) fn attach_sockets(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let entity_skin_slices = &self.animation.current;
        let skin_matrices = &frame.skins;
        let mut socket_updates = Vec::new();
        for (child, att) in self
            .world
            .query_active::<engine_world::BoneSocketAttachment>()
        {
            let (Some(parent_pos), Some(parent_row)) = (
                self.world.world_position(att.parent),
                self.world.get_row(att.parent),
            ) else {
                continue;
            };
            let source = self
                .world
                .component::<engine_world::SkinComponent>(att.parent)
                .map_or(att.parent, |s| s.pose_source);
            let bone_mat = if let Some(&(off, cnt)) = entity_skin_slices.get(&source)
                && cnt > 0
            {
                let b = (att.bone_index as u32).min(cnt - 1);
                skin_matrices
                    .get((off + b) as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY)
            } else if parent_row.tags.contains(EntityTags::WIND_ANIMATED)
                || parent_row.tags.contains(EntityTags::VOXEL_FOLIAGE)
            {
                let variant = foliage_wind_variant(parent_pos);
                let b = (att.bone_index as usize).min(FOLIAGE_BONE_COUNT - 1);
                skin_matrices
                    .get(variant * FOLIAGE_BONE_COUNT + b)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY)
            } else {
                Mat4::IDENTITY
            };
            let parent_rs = Mat4::from_scale_rotation_translation(
                parent_row.transform.scl(),
                parent_row.transform.rot(),
                Vec3::ZERO,
            );
            let combined = parent_rs * bone_mat * att.local_transform;
            let (scl, rot, off_rel) = combined.to_scale_rotation_translation();
            if let Some(&(display_pos, display_rot)) =
                self.extraction_cache.display.get(&att.parent)
            {
                let delta = display_rot * parent_row.transform.rot().inverse();
                self.extraction_cache.display.insert(
                    child,
                    (display_pos + (delta * off_rel).as_dvec3(), delta * rot),
                );
            }
            socket_updates.push((child, parent_pos + off_rel.as_dvec3(), rot, scl));
        }
        for (child, wpos, rot, scl) in socket_updates {
            self.world.set_world_transform(child, wpos, rot, Some(scl));
        }

        Ok(())
    }
}
