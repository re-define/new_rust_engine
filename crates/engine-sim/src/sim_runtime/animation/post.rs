//! Post-evaluation animation stages: PrePhysics pose publication + physical bone targets,
//! PostPhysics dynamic bone blending, and BoneSocket attachment propagation.

use super::*;

impl SimRuntime {
    /// PrePhysics pose publication: copies evaluated UAF palettes into `frame.skins`
    /// and prepares kinematic bone targets / dynamic `JointDrive` motors before `PhysicsSimulation`.
    pub(in crate::sim_runtime) fn publish_poses(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        let phys_in = &mut frame.physics;
        let skin_matrices = &mut frame.skins;
        {
            let roster = self
                .world
                .resource::<simulation::AgentRoster>()
                .map_or(&[][..], |r| r.ids());
            let mut poses = self.world.column_reader::<UafInstance>();
            let mut aliases = anim.crowd_aliases.iter().copied().peekable();
            for input in &anim.inputs {
                while aliases.peek().is_some_and(|&(idx, _, _)| idx < input.index) {
                    aliases.next();
                }
                if aliases
                    .peek()
                    .is_some_and(|&(idx, _, _)| idx == input.index)
                {
                    aliases.next();
                    continue;
                }
                let entity = roster[input.index];
                let Some(uaf) = poses(entity) else { continue };
                if uaf.palette.is_empty() {
                    continue;
                }
                let palette =
                    anim.publication
                        .copy_current(entity, input.index, &uaf.palette, skin_matrices);
                if let Some(state) = anim.physical.get_mut(&entity)
                    && let Some(rig) = anim.rigs.entries.get(&input.skeleton)
                {
                    state.prepare_targets(
                        &self.world,
                        rig.binding.bind_model(),
                        palette,
                        phys_in,
                        input.reset,
                    );
                }
            }
            for &(_, follower_entity, leader_idx) in &anim.crowd_aliases {
                anim.publication.alias_current(follower_entity, leader_idx);
            }
        }
        if !anim.physical.is_empty() {
            for &(id, pos, rot) in &phys_in.pose_targets {
                if self.world.component::<crate::BoneCollider>(id).is_some() {
                    self.world.set_world_transform(id, pos, rot, None);
                }
            }
        }
        anim.publication.finish(&self.world);
        Ok(())
    }

    /// PostPhysics / EndPhysics animation finalization:
    /// 1. Blends synced physical bone poses into published palettes (consuming same-frame
    ///    results on synchronous steps and latest synced results on async steps);
    /// 2. Updates `PoseStage::Published` pose history.
    pub(in crate::sim_runtime) fn finalize_post_physics_animation(
        &mut self,
        frame: &mut Frame<'_>,
    ) -> Result<()> {
        let anim = &mut self.animation;
        let skin_matrices = &mut frame.skins;
        let roster = simulation::AgentRoster::snapshot(&self.world);
        if !anim.physical.is_empty() {
            let entity_skin_slices = &anim.publication.current;
            for input in &anim.inputs {
                let entity = roster.ids()[input.index];
                let Some(state) = anim.physical.get_mut(&entity) else {
                    continue;
                };
                let Some(&(first, len)) = entity_skin_slices.get(&entity) else {
                    continue;
                };
                let palette = &mut skin_matrices[first as usize..(first + len) as usize];
                if let Some(rig) = anim.rigs.entries.get(&input.skeleton) {
                    let (contacts, publish_history) = self
                        .world
                        .component::<UafInstance>(entity)
                        .map_or((Default::default(), false), |u| {
                            (u.contacts, u.simulation().is_none())
                        });
                    state.blend_physics(
                        &self.world,
                        &rig.skeleton,
                        rig.binding.bind_model(),
                        palette,
                        crate::physical::PoseConstraints {
                            rig: rig.binding.full_body.as_ref(),
                            contacts: &contacts,
                            reset: input.reset,
                            sync_step: frame.ctx.time.input.mode() == TimeMode::SingleStep,
                        },
                    );
                    if rig.bank.graph.evaluation().history == engine_uaf::PoseStage::Published
                        && publish_history
                        && let Some(inst) = self.world.component_mut::<UafInstance>(entity)
                    {
                        inst.history.publish(&rig.binding, palette);
                    }
                } else if state.previous.len() == palette.len() {
                    palette.copy_from_slice(&state.previous);
                }
            }
        }
        Ok(())
    }

    pub(in crate::sim_runtime) fn attach_sockets(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        anim.socket_updates.clear();
        let entity_skin_slices = &anim.publication.current;
        let rig_entries = &anim.rigs.entries;
        let skin_matrices = &frame.skins;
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
                let skin_mat = skin_matrices
                    .get((off + b) as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                // `skin_matrices` stores GPU skinning matrices (`pose_model * inv_bind_model`).
                // Multiply by `bind_model` to recover the joint's true model-space transform so
                // bone-local socket props (weapons, shields, VFX anchors) lock onto the joint!
                let bind_mat = self
                    .world
                    .component::<engine_world::SkeletonComponent>(source)
                    .and_then(|sk| rig_entries.get(&sk.0))
                    .and_then(|rig| rig.binding.bind_model().get(b as usize).copied())
                    .unwrap_or(Mat4::IDENTITY);
                skin_mat * bind_mat
            } else if parent_row
                .tags
                .intersects(EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE)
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
            anim.socket_updates
                .push((child, parent_pos + off_rel.as_dvec3(), rot, scl));
        }
        for (child, wpos, rot, scl) in anim.socket_updates.drain(..) {
            self.world.set_world_transform(child, wpos, rot, Some(scl));
        }

        Ok(())
    }
}
