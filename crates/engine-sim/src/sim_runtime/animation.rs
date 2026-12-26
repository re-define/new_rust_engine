use super::*;
mod demand;
mod publication;
use demand::RigConsumers;
pub(super) use publication::PosePublication;
pub use publication::PosePublicationStats;

/// UE6 `UAFMass`-modeled distant crowd phase-bucket key (`> 56 m`, reduced cadence silhouette tier).
/// Actors matching `(skeleton, clip_range, 16-bucket quantized phase, mirrored)` share one FK
/// evaluation and alias the bucket leader's `SkinMatrices` slice in `frame.skins`.
pub(super) const CROWD_PHASE_BUCKETS: u8 = 16;
pub(super) const CROWD_ALIAS_MIN_DIST_SQ: f64 = 56.0 * 56.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct CrowdBucketKey {
    pub skeleton: AssetId,
    pub clip_start: u32,
    pub clip_end: u32,
    pub phase_bucket: u8,
    pub mirrored: bool,
}

#[derive(Default)]
pub(super) struct RigCache {
    pub(super) entries: HashMap<AssetId, RigBinding>,
    consumers: RigConsumers,
    skeleton_cursor: engine_assets::AssetCursor,
    mesh_cursor: engine_assets::AssetCursor,
}

impl RigCache {
    pub(super) fn invalidate_changed(&mut self, assets: &AssetRegistry) {
        let skel_delta = assets.poll_changes_of::<SkeletonAsset>(&mut self.skeleton_cursor);
        let mesh_delta = assets.poll_changes_of::<engine_assets::MeshAsset>(&mut self.mesh_cursor);
        if skel_delta.is_unchanged() && mesh_delta.is_unchanged() {
            return;
        }
        match skel_delta.as_slice() {
            Some(ids) => {
                for &id in ids {
                    self.consumers.dirty |= self.entries.remove(&id).is_some();
                }
            }
            None => {
                self.entries.clear();
                self.consumers = Default::default();
                return;
            }
        }
        match mesh_delta.as_slice() {
            Some(ids) => {
                for &id in ids {
                    self.consumers.invalidate_mesh(id);
                }
            }
            None => {
                self.consumers = Default::default();
            }
        }
    }
    pub(super) fn ensure(
        &mut self,
        assets: &AssetRegistry,
        skeleton: AssetId,
        bank: Option<&Arc<MotionBank>>,
    ) {
        if let Some(bank) = bank
            && skeleton.is_valid()
            && self
                .entries
                .get(&skeleton)
                .is_none_or(|rig| !Arc::ptr_eq(&rig.bank, bank))
            && let Some(asset) = assets.get(AssetHandle::<SkeletonAsset>::new(skeleton))
        {
            self.consumers.dirty = true;
            self.entries.insert(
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

fn same_skeleton(a: &ActorInput, b: &ActorInput) -> bool {
    a.skeleton == b.skeleton
}

impl SimRuntime {
    pub(super) fn evaluate_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt();
        let roster = self
            .world
            .remove_resource::<simulation::AgentRoster>()
            .unwrap_or_default();
        let res = (|| -> Result<()> {
            let anim = &mut self.animation;
            anim.rigs.invalidate_changed(&self.assets);
            anim.selection.clear();
            let mut resize = false;
            // Neighbouring actors usually share a skeleton. Refresh the binding once
            // per contiguous run, preserving selection order and all per-actor slots.
            for group in anim.inputs.chunk_by(same_skeleton) {
                let skeleton = group[0].skeleton;
                let bank = self.locomotion_sets.get(&skeleton).map(|s| &s.0);
                anim.rigs.ensure(&self.assets, skeleton, bank);
                let rig = anim.rigs.entries.get(&skeleton);
                for input in group {
                    anim.selection.push(roster.0[input.index]);
                    if let Some(rig) = rig {
                        resize |= anim
                            .publication
                            .size_changed(input.index, rig.skeleton.joint_names.len());
                    }
                }
            }
            anim.rigs.consumers.refresh(
                &mut self.world,
                &self.assets,
                &roster.0,
                None,
                &mut anim.rigs.entries,
            )?;
            // Keep both foliage palettes at fixed offsets before character data.
            // Keep the actual wind pose, including the previous wind strength.
            let has_wind = self.world.has_foliage_entities()
                || self
                    .world
                    .resource::<engine_world::static_scene::StaticScene>()
                    .is_some_and(|scene| scene.has_wind);
            let foliage = has_wind.then(|| {
                evaluate_foliage_wind_palettes(
                    frame.ctx.time.game_end_s as f32,
                    camera.wind_strength,
                )
            });
            let foliage_size = foliage.as_ref().map_or(0, |m| m.len() * 2);
            let recycled = self
                .extraction_cache
                .resume_frame(std::mem::take(&mut frame.recycled_buffers));
            let mut skin_matrices = anim.prepare_palettes(
                &self.world,
                &roster.0,
                frame.ctx.time.frame_id,
                foliage_size,
                resize,
                recycled,
            )?;
            let (foliage_skin_base, prev_foliage_skin_base) = if let Some(curr) = foliage {
                let curr_len = curr.len() as u32;
                skin_matrices[..curr.len()].copy_from_slice(&curr);
                let previous = if !frame.ctx.time.resets_history()
                    && self.last_foliage_pose.len() == curr.len()
                {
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
            anim.crowd_leaders.clear();
            anim.crowd_aliases.clear();
            let entity_prev_skin_slices = &mut anim.publication.previous;
            let mut jobs = Vec::with_capacity(anim.inputs.len());
            let mut selected = self
                .world
                .select_mut::<UafInstance>(&anim.selection)?
                .into_iter();
            for group in anim.inputs.chunk_by(same_skeleton) {
                let skeleton = group[0].skeleton;
                let binding = anim.rigs.entries.get(&skeleton);
                let stack = self
                    .locomotion_sets
                    .get(&skeleton)
                    .map_or(&self.uaf_stack, |s| &s.1);
                for (input, instance) in group.iter().zip(&mut selected) {
                    let Some(uaf) = instance else { continue };
                    let entity = roster.0[input.index];
                    let Some(rig) = binding else {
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
                    let force_full = anim.rigs.consumers.needs_full_skeleton(entity);

                    // `UAFMass` distant crowd phase-bucket deduplication:
                    // Distant `> 56 m` reduced-cadence (`<= 30 Hz`) silhouette actors without sockets,
                    // physical bones, warp targets, simulation graphs, modules, or upper-body
                    // overlays alias a single leader's evaluated `SkinMatrices` slice per 16-bucket phase.
                    let can_crowd_alias = !reset
                        && !frame.ctx.time.resets_history()
                        && !force_full
                        && input.interval >= 1.0 / 31.0
                        && camera.world_pos.distance_squared(input.position) > CROWD_ALIAS_MIN_DIST_SQ
                        && !anim.physical.contains_key(&entity)
                        && input.targets.is_empty()
                        && uaf.simulation().is_none()
                        && !uaf.has_module()
                        && !uaf.upper_body_overlay
                        && !uaf.palette.is_empty()
                        && uaf.palette.len() == rig.skeleton.joint_names.len();
                    if can_crowd_alias
                        && let Some(range) = uaf.desired_clip_range.as_ref()
                        && !range.is_empty()
                    {
                        let clip_len = range.len().max(1);
                        let rel = uaf.current_sample.saturating_sub(range.start) % clip_len;
                        let frac = ((rel as f32 + uaf.sample_fraction) / clip_len as f32).fract();
                        let phase_bucket = ((frac.clamp(0.0, 0.9999)
                            * f32::from(CROWD_PHASE_BUCKETS))
                            as u8)
                            % CROWD_PHASE_BUCKETS;
                        let bucket_key = CrowdBucketKey {
                            skeleton,
                            clip_start: range.start as u32,
                            clip_end: range.end as u32,
                            phase_bucket,
                            mirrored: uaf.mirrored,
                        };
                        if let Some(&(leader_idx, leader_entity)) =
                            anim.crowd_leaders.get(&bucket_key)
                        {
                            // Advance scalar playback clock lightly so phase walks smoothly across buckets.
                            let adv = uaf.sample_fraction
                                + dt.max(0.0) * rig.bank.fps * uaf.playback_speed.clamp(0.45, 1.85);
                            let next_rel = (rel + adv.floor() as usize) % clip_len;
                            uaf.current_sample = range.start + next_rel;
                            uaf.sample_fraction = adv.fract();
                            uaf.clip_time_s += dt.max(0.0);
                            if let Some(&leader_prev) = entity_prev_skin_slices.get(&leader_entity)
                            {
                                entity_prev_skin_slices.insert(entity, leader_prev);
                            } else if let Some(&slice) = anim.publication.current.get(&entity) {
                                entity_prev_skin_slices.insert(entity, slice);
                            }
                            anim.crowd_aliases.push((input.index, entity, leader_idx));
                            continue;
                        }
                        anim.crowd_leaders
                            .insert(bucket_key, (input.index, entity));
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
                    jobs.push(PoseJob {
                    instance: uaf,
                    skeleton: &rig.skeleton,
                    binding: &rig.binding,
                    stack,
                    interval: input.interval,
                    reset,
                    force_full_skeleton: force_full,
                    bone_lod: u8::from(input.interval > 0.0 && !force_full),
                    mover_active: input.mover_active,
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
        }
        // Run PreExecute (`ExecuteBindings_GT`) AND Execute (`ExecuteBindings_WT`, committing staged
        // Input variables into `working`) BEFORE dispatching worker pose jobs so Input bindings take
        // effect on Frame N without 1-frame delay.
        for job in &mut jobs {
            if let Some(module) = job.instance.module_instance_mut() {
                module.begin_frame();
                module.run_tick_group_phase(
                    engine_uaf::TickGroup::PrePhysics,
                    engine_uaf::ScriptEventPhase::PreExecute,
                    dt,
                    |_, _| {},
                );
                module.run_tick_group_phase(
                    engine_uaf::TickGroup::PrePhysics,
                    engine_uaf::ScriptEventPhase::Execute,
                    dt,
                    |_, _| {},
                );
            }
        }
        if anim.rigs.entries.len() > 1 {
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
            if actor.simulation().is_some() && job.mover_active {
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
        })();
        self.world.insert_resource(roster);
        res
    }
    /// PrePhysics pose publication: copies evaluated UAF palettes into `frame.skins`
    /// and prepares kinematic bone targets / dynamic `JointDrive` motors before `PhysicsSimulation`.
    pub(super) fn publish_poses(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        let phys_in = &mut frame.physics;
        let skin_matrices = &mut frame.skins;
        {
            let roster = self
                .world
                .resource::<simulation::AgentRoster>()
                .map_or(&[][..], |r| r.0.as_slice());
            let mut poses = self.world.column_reader::<UafInstance>();
            let mut aliases = anim.crowd_aliases.iter().copied().peekable();
            for input in &anim.inputs {
                while aliases.peek().is_some_and(|&(idx, _, _)| idx < input.index) {
                    aliases.next();
                }
                if aliases.peek().is_some_and(|&(idx, _, _)| idx == input.index) {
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
    /// 2. Updates `PoseStage::Published` pose history;
    /// 3. Runs `TickGroup::PostPhysics` UAF module events, triggers `EndTick` output variable
    ///    publication, and flushes deferred game-thread `ModuleActionEvent`s.
    pub(super) fn finalize_post_physics_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let dt = frame.ctx.dt();
        let anim = &mut self.animation;
        let skin_matrices = &mut frame.skins;
        let roster = self
            .world
            .remove_resource::<simulation::AgentRoster>()
            .unwrap_or_default();
        if !anim.physical.is_empty() {
            let entity_skin_slices = &anim.publication.current;
            for input in &anim.inputs {
                let entity = roster.0[input.index];
                let Some(state) = anim.physical.get_mut(&entity) else {
                    continue;
                };
                let Some(&(first, len)) = entity_skin_slices.get(&entity) else {
                    continue;
                };
                let palette = &mut skin_matrices[first as usize..(first + len) as usize];
                if let Some(rig) = anim.rigs.entries.get(&input.skeleton) {
                    let contacts = self
                        .world
                        .component::<UafInstance>(entity)
                        .map(|u| u.contacts)
                        .unwrap_or_default();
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
                        && self
                            .world
                            .component::<UafInstance>(entity)
                            .is_some_and(|inst| inst.simulation().is_none())
                        && let Some(inst) = self.world.component_mut::<UafInstance>(entity)
                    {
                        inst.history.publish(&rig.binding, palette);
                    }
                } else if state.previous.len() == palette.len() {
                    palette.copy_from_slice(&state.previous);
                }
            }
        }
        for input in &anim.inputs {
            let entity = roster.0[input.index];
            // Check read-only before calling `component_mut` so actors without a `UafModule`
            // do not bump ECS `change_tick` and invalidate `PosePublication`'s dormant cache!
            if !self
                .world
                .component::<UafInstance>(entity)
                .is_some_and(|inst| inst.has_module())
            {
                continue;
            }
            if let Some(inst) = self.world.component_mut::<UafInstance>(entity)
                && let Some(module) = inst.module_instance_mut()
            {
                module.run_tick_group(engine_uaf::TickGroup::EndPhysics, dt, |_, _| {});
                module.run_tick_group(engine_uaf::TickGroup::PostPhysics, dt, |_, _| {});
                module.flush_main_thread_actions();
            }
        }
        self.world.insert_resource(roster);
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
                    .and_then(|sk| self.animation.rigs.entries.get(&sk.0))
                    .and_then(|rig| rig.binding.bind_model().get(b as usize).copied())
                    .unwrap_or(Mat4::IDENTITY);
                skin_mat * bind_mat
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
        // Propagate any dirty non-skeletal SceneGraph LocalTransform hierarchies in topological depth order.
        self.world.propagate_hierarchy_transforms();

        Ok(())
    }
}
