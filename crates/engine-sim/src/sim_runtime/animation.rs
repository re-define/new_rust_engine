use super::*;
mod crowd;
mod demand;
mod post;
mod publication;

use demand::RigConsumers;
pub(super) use publication::PosePublication;
pub use publication::PosePublicationStats;

#[derive(Default)]
pub(super) struct RigCache {
    pub(super) entries: HashMap<AssetId, RigBinding>,
    consumers: RigConsumers,
    skeleton_cursor: engine_assets::AssetCursor,
    mesh_cursor: engine_assets::AssetCursor,
}

impl RigCache {
    pub(super) fn invalidate_binding(&mut self, id: AssetId) {
        self.consumers.dirty |=
            self.entries.remove(&id).is_some() || self.consumers.tracked.contains(&id);
    }

    pub(super) fn invalidate_changed(&mut self, assets: &AssetRegistry) {
        let skel_delta = assets.poll_changes_of::<SkeletonAsset>(&mut self.skeleton_cursor);
        let mesh_delta = assets.poll_changes_of::<engine_assets::MeshAsset>(&mut self.mesh_cursor);
        if skel_delta.is_unchanged() && mesh_delta.is_unchanged() {
            return;
        }
        match skel_delta.as_slice() {
            Some(ids) => {
                for &id in ids {
                    self.invalidate_binding(id);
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
        if !skeleton.is_valid() {
            return;
        }
        let Some(bank) = bank else {
            self.consumers.dirty |= self.entries.remove(&skeleton).is_some();
            return;
        };
        if self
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
    let speed = Vec3::new(velocity.x, 0., velocity.z).length();
    // An explicit action family is a hard constraint. Otherwise a
    // configured database chooses the gait from the live query.
    let (clip, natural) = if let Some((style, natural)) = hint {
        (
            bank.sample_range_by_prefix(style),
            if style == "idle" { 0. } else { natural },
        )
    } else if bank.pose_search_dimensions().is_some() {
        let natural = bank
            .poses
            .get(uaf.current_sample)
            .map_or(0., |p| p.ground_velocity.length());
        (None, natural)
    } else {
        bank.locomotion_range(speed)
    };
    let changed = uaf.desired_clip_range != clip;
    uaf.playback_speed = if natural <= 1e-4 {
        1.
    } else if hint.is_none()
        && let (Some(limits), Some(range)) = (uaf.wanted_play_rate, clip.as_ref())
        && let Some(rate) = bank.loop_playback_rate(range, speed, limits)
    {
        rate
    } else {
        (speed / natural.max(0.4)).clamp(0.70, 1.65)
    };
    uaf.desired_clip_range = clip;

    changed
}

fn same_skeleton(a: &ActorInput, b: &ActorInput) -> bool {
    a.skeleton == b.skeleton
}

fn fill_foliage_palettes(
    foliage: Option<Vec<Mat4>>,
    resets_history: bool,
    last_foliage_pose: &mut Vec<Mat4>,
    skin_matrices: &mut [Mat4],
) -> (Option<u32>, Option<u32>) {
    if let Some(curr) = foliage {
        let curr_len = curr.len() as u32;
        skin_matrices[..curr.len()].copy_from_slice(&curr);
        let previous = if !resets_history && last_foliage_pose.len() == curr.len() {
            last_foliage_pose.as_slice()
        } else {
            curr.as_slice()
        };
        skin_matrices[curr.len()..curr.len() * 2].copy_from_slice(previous);
        *last_foliage_pose = curr;
        (Some(0), Some(curr_len))
    } else {
        last_foliage_pose.clear();
        (None, None)
    }
}

fn record_previous_palette(
    publication: &mut PosePublication,
    entity: EntityId,
    previous: Option<&[Mat4]>,
    resets_history: bool,
    skin_matrices: &mut Vec<Mat4>,
) {
    // Pose cadence resets on state/clip changes. The last displayed
    // palette is still the source of vertex motion on those frames.
    if let Some(previous) = previous {
        let slice = (skin_matrices.len() as u32, previous.len() as u32);
        skin_matrices.extend_from_slice(previous);
        publication.previous.insert(entity, slice);
    } else if resets_history {
        if let Some(&slice) = publication.current.get(&entity) {
            publication.previous.insert(entity, slice);
        }
    } else {
        publication.previous.remove(&entity);
    }
}

impl SimRuntime {
    fn refresh_animation_rigs(&mut self, roster: &[EntityId]) -> Result<bool> {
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
                anim.selection.push(roster[input.index]);
                if let Some(rig) = rig {
                    resize |= anim
                        .publication
                        .size_changed(input.index, rig.skeleton.joint_names.len());
                }
            }
        }
        anim.rigs.refresh_consumers(
            &mut self.world,
            &self.assets,
            roster,
            &self.locomotion_sets,
            &mut anim.physical,
        )?;
        Ok(resize)
    }

    fn prepare_animation_palettes(
        &mut self,
        frame: &mut Frame<'_>,
        roster: &[EntityId],
        resize: bool,
    ) -> Result<Vec<Mat4>> {
        // Keep both foliage palettes at fixed offsets before character data.
        // Keep the actual wind pose, including the previous wind strength.
        let has_wind = self.world.has_foliage_entities()
            || self.world.has_fast_geo_wind()
            || self
                .world
                .resource::<engine_world::static_scene::StaticScene>()
                .is_some_and(|scene| scene.has_wind);
        let foliage = has_wind.then(|| {
            evaluate_foliage_wind_palettes(
                frame.ctx.time.game_end_s as f32,
                frame.camera.wind_strength,
            )
        });
        let foliage_size = foliage.as_ref().map_or(0, |m| m.len() * 2);
        let recycled = self
            .extraction_cache
            .resume_frame(std::mem::take(&mut frame.recycled_buffers));
        let mut skin_matrices = self.animation.prepare_palettes(
            &self.world,
            roster,
            frame.ctx.time.frame_id,
            foliage_size,
            resize,
            recycled,
        )?;
        frame.foliage = fill_foliage_palettes(
            foliage,
            frame.ctx.time.resets_history(),
            &mut self.last_foliage_pose,
            &mut skin_matrices,
        );
        Ok(skin_matrices)
    }

    pub(super) fn evaluate_animation(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let camera = frame.camera;
        let dt = frame.ctx.dt();
        let resets_history = frame.ctx.time.resets_history();
        let roster = simulation::AgentRoster::snapshot(&self.world);
        let resize = self.refresh_animation_rigs(roster.ids())?;
        let mut skin_matrices = self.prepare_animation_palettes(frame, roster.ids(), resize)?;
        // Input bindings belong to this frame's pose writes. Check for external
        // restores first, and take the publication cursor after the workers.
        self.prepare_animation_modules(frame)?;

        // Copy the last displayed palettes directly into the immutable frame before
        // workers overwrite the actors' persistent palettes. Sleepers alias the resident slice.
        let anim = &mut self.animation;
        anim.crowd_candidates.clear();
        anim.crowd_aliases.clear();
        let mut distant = Vec::new();
        let mut jobs = Vec::with_capacity(anim.inputs.len());
        let mut selected = self
            .world
            .select_mut::<UafInstance>(&anim.selection)?
            .into_iter();
        for group in anim.inputs.chunk_by_mut(same_skeleton) {
            let skeleton = group[0].skeleton;
            let binding = anim.rigs.entries.get(&skeleton);
            let stack = self
                .locomotion_sets
                .get(&skeleton)
                .map_or(&self.uaf_stack, |s| &s.1);
            for (input, instance) in group.iter_mut().zip(&mut selected) {
                let Some(uaf) = instance else { continue };
                let entity = roster.ids()[input.index];
                let Some(rig) = binding else {
                    uaf.defer_display_reset();
                    if let Some(&slice) = anim.publication.current.get(&entity) {
                        anim.publication.previous.insert(entity, slice);
                    }
                    continue;
                };
                // Keep animation, crowd eligibility and physical targets on
                // the same discontinuity, including late rig availability.
                input.reset |= uaf.take_deferred_display_reset();
                let mut reset = input.reset;
                if uaf.simulation().is_none() {
                    if input.reset || resets_history {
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
                let (binding, force_full) = anim.rigs.consumers.resolve(entity, rig);
                let has_previous = !resets_history
                    && !uaf.palette.is_empty()
                    && uaf.palette.len() == rig.skeleton.joint_names.len();
                let job = PoseJob {
                    instance: uaf,
                    skeleton: &rig.skeleton,
                    binding,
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
                        leg_bone_lengths: binding.leg_bone_lengths,
                    },
                };
                if has_previous
                    && !anim.physical.contains_key(&entity)
                    && crowd::candidate(&job, camera.world_pos)
                {
                    anim.crowd_candidates.push((input.index, entity));
                    distant.push(job);
                    continue;
                }
                let previous = has_previous.then(|| {
                    anim.physical
                        .get(&entity)
                        .map(|p| p.previous.as_slice())
                        .filter(|p| p.len() == job.instance.palette.len())
                        .unwrap_or(&job.instance.palette)
                });
                record_previous_palette(
                    &mut anim.publication,
                    entity,
                    previous,
                    resets_history,
                    &mut skin_matrices,
                );
                jobs.push(job);
            }
        }
        if anim.rigs.entries.len() > 1 {
            jobs.sort_unstable_by_key(|job| job.skeleton as *const SkeletonAsset);
        }
        self.evaluated_poses = anim.fixed_evaluations
            + evaluate_pose_jobs(&self.workers, &mut jobs)
            + crowd::evaluate(
                &self.workers,
                &mut distant,
                &anim.crowd_candidates,
                &mut anim.crowd_aliases,
                &mut anim.publication,
                &mut skin_matrices,
            );
        // Worker order is by rig for locality. Make the public event order independent
        // of allocation addresses, worker count, and ECS row migration.
        for job in jobs.into_iter().chain(distant) {
            let actor = job.instance;
            anim.publication.stats.solved_joints += actor.solved_joints;
            anim.publication.stats.total_joints += actor.palette.len();
            // Fixed-step notifications are collected only at the movement
            // boundary, including frames where the Mover is now dormant.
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
        frame.skins = skin_matrices;
        Ok(())
    }
}
