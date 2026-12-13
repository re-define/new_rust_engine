use super::*;

impl EngineRuntime {
    pub(super) fn evaluate_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt;
        let anim = &mut self.animation;
        let palette_size = anim.palette_capacity;
        // Keep both foliage palettes at fixed offsets before character data.
        // Keep the actual wind pose, including the previous wind strength.
        let foliage = self
            .world
            .has_foliage_entities()
            .then(|| evaluate_foliage_wind_palettes(self.elapsed_s, camera.wind_strength));
        let foliage_size = foliage.as_ref().map_or(0, |m| m.len() * 2);
        let mut skin_matrices = self.extraction_cache.begin_frame(
            self.render_thread.take_buffers(),
            palette_size + foliage_size,
        );
        let (foliage_skin_base, prev_foliage_skin_base) = if let Some(curr) = foliage {
            let curr_len = curr.len() as u32;
            skin_matrices.extend_from_slice(&curr);
            let previous = if self.last_foliage_pose.len() == curr.len() {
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
        let selected =
            simulation::selected_mut(&mut self.npcs, anim.inputs.iter().map(|a| a.index));
        for (input, (_, npc)) in anim.inputs.iter().zip(selected) {
            let Some(rig) = anim.rigs.get(&input.skeleton) else {
                continue;
            };
            // Pose cadence resets on state/clip changes. The last displayed
            // palette is still the source of vertex motion on those frames.
            if !npc.uaf.palette.is_empty()
                && npc.uaf.palette.len() == rig.skeleton.joint_names.len()
            {
                let slice = (skin_matrices.len() as u32, npc.uaf.palette.len() as u32);
                let previous = anim
                    .physical
                    .get(&npc.entity)
                    .map(|p| p.previous.as_slice())
                    .filter(|p| p.len() == npc.uaf.palette.len())
                    .unwrap_or(&npc.uaf.palette);
                skin_matrices.extend_from_slice(previous);
                entity_prev_skin_slices.insert(npc.entity, slice);
            }
            let stack = self
                .locomotion_sets
                .get(&input.skeleton)
                .map_or(&self.uaf_stack, |s| &s.1);
            jobs.push(PoseJob {
                instance: &mut npc.uaf,
                skeleton: &rig.skeleton,
                binding: &rig.binding,
                stack,
                interval: input.interval,
                reset: input.reset,
                ctx: UafEvalContext {
                    dt,
                    world_pos: npc.mover.state.position,
                    world_rot: npc.mover.state.orientation,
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
        let mut inputs = anim.inputs.iter().peekable();
        for (index, npc) in self.npcs.iter().enumerate() {
            let current = inputs.next_if(|a| a.index == index);
            let dormant = current.is_none();
            if npc.uaf.palette.is_empty() || !self.world.is_alive(npc.entity) {
                continue;
            }
            let slice = (skin_matrices.len() as u32, npc.uaf.palette.len() as u32);
            skin_matrices.extend_from_slice(&npc.uaf.palette);
            if let Some(state) = anim.physical.get_mut(&npc.entity) {
                let palette = &mut skin_matrices[slice.0 as usize..];
                if let Some(rig) = current.and_then(|input| anim.rigs.get(&input.skeleton)) {
                    state.apply(&self.world, &rig.skeleton, palette, phys_in);
                } else if state.previous.len() == palette.len() {
                    palette.copy_from_slice(&state.previous);
                }
            }
            entity_skin_slices.insert(npc.entity, slice);
            // Dormant poses did not change. A first evaluation or a changed
            // skeleton, however, has no compatible history for any of its parts.
            if dormant {
                entity_prev_skin_slices.insert(npc.entity, slice);
            }
            let previous = entity_prev_skin_slices.get(&npc.entity).copied();
            for child in self.world.children(npc.entity) {
                entity_skin_slices.insert(child, slice);
                if let Some(prev) = previous {
                    entity_prev_skin_slices.insert(child, prev);
                }
            }
        }

        anim.palette_capacity += skin_matrices.len() - before;
        if !anim.physical.is_empty() {
            for &(id, pos, rot) in &phys_in.kinematic_targets {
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
        if !self.world.bone_attachments().is_empty() {
            let mut socket_updates: Vec<(EntityId, DVec3, Quat, Vec3)> =
                Vec::with_capacity(self.world.bone_attachments().len());
            for (&child, att) in self.world.bone_attachments() {
                let (Some(parent_pos), Some(parent_row)) = (
                    self.world.world_position(att.parent),
                    self.world.get_row(att.parent),
                ) else {
                    continue;
                };
                let bone_mat = if let Some(&(off, cnt)) = entity_skin_slices.get(&att.parent)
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
        }

        Ok(())
    }
}
