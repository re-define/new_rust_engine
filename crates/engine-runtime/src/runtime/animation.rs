use super::*;
mod demand;
mod publication;
pub(super) use demand::RigConsumers;
pub(super) use publication::PosePublication;
pub use publication::PosePublicationStats;

impl AnimationScratch {
    pub(super) fn refresh_bindings(&mut self, assets: &AssetRegistry) {
        let anim = self;
        if assets.revision() != anim.revision {
            let (revision, delta) = assets.changes_since(anim.revision);
            match delta {
                Some(changes) => {
                    for change in changes {
                        if let Some(rig) = change.cast::<SkeletonAsset>() {
                            anim.consumers.dirty |= anim.rigs.remove(&rig.id).is_some();
                        } else if let Some(mesh) = change.cast::<engine_assets::MeshAsset>() {
                            anim.consumers.invalidate_mesh(mesh.id);
                        }
                    }
                }
                None => {
                    anim.rigs.clear();
                    anim.consumers = Default::default();
                }
            }
            anim.revision = revision;
        }
    }
    pub(super) fn ensure_rig(
        &mut self,
        assets: &AssetRegistry,
        skeleton: AssetId,
        bank: Option<&Arc<MotionBank>>,
    ) {
        let anim = self;
        if let Some(bank) = bank
            && skeleton.is_valid()
            && anim
                .rigs
                .get(&skeleton)
                .is_none_or(|rig| !Arc::ptr_eq(&rig.bank, bank))
            && let Some(asset) = assets.get(AssetHandle::<SkeletonAsset>::new(skeleton))
        {
            anim.consumers.dirty = true;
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
}

pub(super) fn set_gait(
    uaf: &mut UafInstance,
    bank: &MotionBank,
    hint: Option<(&str, f32)>,
    velocity: Vec3,
) -> bool {
    let v = velocity;
    let speed = Vec3::new(v.x, 0., v.z).length();
    // An explicit action family is a hard constraint. Otherwise a
    // configured database chooses the gait from the live query.
    let (clip, natural) = if bank.pose_search_dimensions().is_some() && hint.is_none() {
        let natural = bank
            .poses
            .get(uaf.current_sample)
            .map_or(0., |p| p.ground_velocity.length());
        (None, natural)
    } else {
        let (style, natural) = hint.unwrap_or_else(|| bank.graph.locomotion(speed));
        (
            bank.sample_range_by_prefix(style),
            if style == "idle" { 0. } else { natural },
        )
    };
    let changed = uaf.desired_clip_range != clip;
    uaf.desired_clip_range = clip;
    uaf.playback_speed = if natural <= 1e-4 {
        1.
    } else {
        (speed / natural.max(0.4)).clamp(0.70, 1.65)
    };

    changed
}

impl EngineRuntime {
    pub(super) fn evaluate_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt();
        let anim = &mut self.animation;
        anim.refresh_bindings(&self.assets);
        anim.selection.clear();
        let mut resize = false;
        for i in 0..anim.inputs.len() {
            let ActorInput {
                index, skeleton, ..
            } = anim.inputs[i];
            anim.selection.push(self.agent_ids[index]);
            let bank = self
                .locomotion_sets
                .get(&skeleton)
                .map(|s| &s.0)
                .or(self.motion_bank.as_ref());
            anim.ensure_rig(&self.assets, skeleton, bank);
            if let Some(rig) = anim.rigs.get(&skeleton) {
                resize |= anim
                    .publication
                    .size_changed(index, rig.skeleton.joint_names.len());
            }
        }
        anim.consumers.refresh(
            &mut self.world,
            &self.assets,
            &self.agent_ids,
            self.shared_skeleton.map(|s| s.id),
            &mut anim.rigs,
        )?;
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
        let recycled = self
            .extraction_cache
            .resume_frame(self.render_thread.take_buffers());
        let mut skin_matrices = anim.prepare_palettes(
            &self.world,
            &self.agent_ids,
            frame.ctx.time.frame_id,
            foliage_size,
            resize,
            recycled,
        )?;
        let (foliage_skin_base, prev_foliage_skin_base) = if let Some(curr) = foliage {
            let curr_len = curr.len() as u32;
            skin_matrices[..curr.len()].copy_from_slice(&curr);
            let previous =
                if !frame.ctx.time.resets_history() && self.last_foliage_pose.len() == curr.len() {
                    &self.last_foliage_pose
                } else {
                    &curr
                };
            skin_matrices[curr.len()..foliage_size].copy_from_slice(previous);
            self.last_foliage_pose = curr;
            (Some(0), Some(curr_len))
        } else {
            self.last_foliage_pose.clear();
            (None, None)
        };

        // Copy the last displayed palettes directly into the immutable frame before
        // workers overwrite the actors' persistent palettes. Sleepers alias the resident slice.
        let entity_prev_skin_slices = &mut anim.publication.previous;
        let mut jobs = Vec::with_capacity(anim.inputs.len());
        let selected = self.world.select_mut::<UafInstance>(&anim.selection)?;
        for (input, instance) in anim.inputs.iter().zip(selected) {
            let Some(uaf) = instance else { continue };
            let entity = self.agent_ids[input.index];
            let Some(rig) = anim.rigs.get(&input.skeleton) else {
                if let Some(&slice) = anim.publication.current.get(&entity) {
                    entity_prev_skin_slices.insert(entity, slice);
                }
                continue;
            };
            let mut reset = input.reset;
            if uaf.simulation().is_none() {
                if input.reset || frame.ctx.time.resets_history() {
                    uaf.history.clear();
                }
                if input.cold {
                    if uaf.desired_clip_range.is_none() {
                        uaf.desired_clip_range = rig.bank.sample_range_by_prefix("idle");
                    }
                } else {
                    reset |= set_gait(uaf, &rig.bank, input.clip, input.physics.velocity);
                }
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
            } else if frame.ctx.time.resets_history() {
                if let Some(&slice) = anim.publication.current.get(&entity) {
                    entity_prev_skin_slices.insert(entity, slice);
                }
            } else {
                entity_prev_skin_slices.remove(&entity);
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
        self.evaluated_poses =
            anim.fixed_evaluations + evaluate_pose_jobs(&self.workers, &mut jobs);
        // Worker order is by rig for locality. Make the public event order independent
        // of allocation addresses, worker count, and ECS row migration.
        for job in jobs {
            let actor = job.instance;
            anim.publication.stats.solved_joints += actor.solved_joints;
            anim.publication.stats.total_joints += actor.palette.len();
            if actor.simulation().is_some() {
                continue;
            }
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
        frame.skins = skin_matrices;
        Ok(())
    }
    pub(super) fn publish_poses(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        let phys_in = &mut frame.physics;
        let skin_matrices = &mut frame.skins;
        {
            let mut poses = self.world.column_reader::<UafInstance>();
            for input in &anim.inputs {
                let entity = self.agent_ids[input.index];
                let Some(uaf) = poses(entity) else { continue };
                if uaf.palette.is_empty() {
                    continue;
                }
                let palette =
                    anim.publication
                        .copy_current(input.index, &uaf.palette, skin_matrices);
                if let Some(state) = anim.physical.get_mut(&entity) {
                    if let Some(rig) = anim.rigs.get(&input.skeleton) {
                        state.apply(
                            &self.world,
                            &rig.skeleton,
                            palette,
                            phys_in,
                            crate::physical::PoseConstraints {
                                rig: rig.binding.full_body.as_ref(),
                                contacts: &uaf.contacts,
                                reset: input.reset,
                            },
                        );
                    } else if state.previous.len() == palette.len() {
                        palette.copy_from_slice(&state.previous);
                    }
                }
            }
        }
        let entity_skin_slices = &anim.publication.current;
        if !anim.physical.is_empty() {
            // Only physical overrides can differ from the already recorded post-IK pose.
            for input in &anim.inputs {
                let entity = self.agent_ids[input.index];
                if anim.physical.contains_key(&entity)
                    && let Some(rig) = anim.rigs.get(&input.skeleton)
                    && rig.bank.graph.evaluation().history == engine_uaf::PoseStage::Published
                    && let Some(&(first, len)) = entity_skin_slices.get(&entity)
                    && let Some(inst) = self.world.component_mut::<UafInstance>(entity)
                    && inst.simulation().is_none()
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
        anim.publication.finish(&self.world);
        Ok(())
    }
    pub(super) fn attach_sockets(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let entity_skin_slices = &self.animation.publication.current;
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
