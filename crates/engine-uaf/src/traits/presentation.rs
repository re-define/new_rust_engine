//! Pose cadence, worker-local scratch and publication of display-space skin matrices.
mod skinning;
pub use skinning::bake_skin_matrices_bound;
use skinning::{display_pose, forward_kinematics, local_matrix, skin_palette};

use super::{CompactPose, TraitStack, UafEvalContext, UafInstance};
use crate::motion_bank::lod::JointPlan;
use crate::{AnimState, PoseStage, SkeletonBankBinding, program::EvaluationVm};
use engine_assets::SkeletonAsset;
use engine_core::motion::RootMotionDelta;
use engine_jobs::WorkerPool;
use glam::Mat4;
use std::{cell::RefCell, sync::Arc};

/// Pose updates can run at a lower frequency than presentation. Keep the real
/// elapsed time and distribute the first deadline across the crowd.
#[derive(Default, Clone, Debug)]
pub(crate) struct PoseCadence {
    pub(super) interval: f32,
    elapsed: f32,
    sample_span: f32,
    until_next: f32,
    warm: bool,
    alpha: f32,
    plan: Option<Arc<JointPlan>>,
    steady_valid: bool,
    last_grounded: bool,
    last_dashing: bool,
    last_sliding: bool,
    last_vel: glam::Vec3,
    last_desired_speed: f32,
    last_rot: glam::Quat,
}

impl PoseCadence {
    #[inline]
    pub(super) fn invalidate(&mut self) {
        self.interval = 0.0;
        self.elapsed = 0.0;
        self.sample_span = 0.0;
        self.until_next = 0.0;
        self.warm = false;
        self.alpha = 1.0;
        self.steady_valid = false;
    }

    #[inline]
    fn will_skip_steady(&self, ctx: &UafEvalContext, interval: f32) -> bool {
        self.warm
            && self.steady_valid
            && interval > 0.0
            && ctx.dt < interval
            && (self.interval - interval).abs() <= 1e-6
            && (self.sample_span - interval).abs() <= 1e-5
            && self.until_next - ctx.dt > 0.0
            && self.last_grounded == ctx.physics.grounded
            && self.last_dashing == ctx.physics.dashing
            && self.last_sliding == ctx.physics.slide_phase.is_some()
            && ctx.physics.jumps == 0
            && self.last_vel.distance_squared(ctx.physics.velocity) <= 1e-6
            && (self.last_desired_speed - ctx.trajectory.desired_speed).abs() <= 1e-3
            && self.last_rot.dot(ctx.world_rot).abs() >= 0.999_999
    }

    #[inline]
    fn record_inputs(&mut self, ctx: &UafEvalContext) {
        self.steady_valid = true;
        self.last_grounded = ctx.physics.grounded;
        self.last_dashing = ctx.physics.dashing;
        self.last_sliding = ctx.physics.slide_phase.is_some();
        self.last_vel = ctx.physics.velocity;
        self.last_desired_speed = ctx.trajectory.desired_speed;
        self.last_rot = ctx.world_rot;
    }
    pub(super) fn tick(
        &mut self,
        dt: f32,
        interval: f32,
        id: u32,
        force: bool,
    ) -> (Option<f32>, f32) {
        if !force && dt <= 0.0 {
            return (None, self.alpha);
        }
        self.elapsed += dt;
        let prev_interval = self.interval;
        self.interval = interval;

        // Smoothly catch up display lag when waking from a warm throttled tier into a
        // faster tier (e.g. 15 Hz -> 30 Hz or 30 Hz -> Full) without snapping alpha to 1.0.
        let shrinking = !force
            && self.warm
            && (interval <= 0.0 || dt < interval)
            && self.sample_span > interval + 1e-5;
        if shrinking {
            self.until_next -= dt * 1.5;
            if self.until_next > 0.0 {
                let alpha = (1.0 - self.until_next / self.sample_span.max(1e-6)).clamp(0., 1.);
                return (None, alpha);
            }
            let overshoot = -self.until_next;
            let delta = std::mem::take(&mut self.elapsed);
            if interval <= 0.0 {
                if delta <= 1e-6 || overshoot >= delta {
                    self.warm = false;
                    self.sample_span = 0.0;
                    self.until_next = 0.0;
                    return ((delta > 0.0).then_some(delta), 1.0);
                }
                self.sample_span = delta;
                self.until_next = (delta - overshoot).max(1e-6);
                return (Some(delta), (overshoot / delta).clamp(0., 1.));
            }
            let span = delta.max(interval);
            self.sample_span = span;
            self.until_next = (span - overshoot).clamp(1e-6, span);
            let alpha = (overshoot / span).clamp(0., 1.);
            return (Some(delta), alpha);
        }

        self.until_next -= dt;
        let hard_reset = force || interval <= 0. || dt >= interval;
        let tier_changed = (interval - prev_interval).abs() > 1e-6;
        let smooth_tier_shift = !hard_reset && tier_changed && self.warm && prev_interval > 0.;
        let reset = hard_reset || (tier_changed && !smooth_tier_shift);
        if reset {
            let delta = std::mem::take(&mut self.elapsed);
            self.sample_span = interval;
            // Use the entire period, not its last half. A multiplicative
            // permutation also disperses IDs spaced by a mesh-part count.
            // Center the bins so zero never issues a second immediate tick.
            let bin = id.wrapping_mul(0x9e37_79b1) >> 16;
            self.until_next = interval * ((bin as f32 + 0.5) / 65536.);
            self.warm = false;
            return (Some(delta), 1.);
        }
        if self.until_next <= 0. {
            let delta = std::mem::take(&mut self.elapsed);
            self.sample_span = interval;
            // Carry fractional overshoot at non-integral display rates, and derive alpha
            // directly from remaining time so tick frames advance continuously instead of
            // stalling at alpha = 0 and leaping 2x on the following tick.
            self.until_next += interval;
            self.warm = true;
            let alpha = if interval > 1e-6 {
                (1.0 - self.until_next / interval).clamp(0., 1.)
            } else {
                1.
            };
            (Some(delta), alpha)
        } else {
            let span = if self.sample_span > 1e-6 {
                self.sample_span
            } else {
                interval
            };
            let alpha = if self.warm && span > 1e-6 {
                (1.0 - self.until_next / span).clamp(0., 1.)
            } else {
                1.
            };
            (None, alpha)
        }
    }
}

pub struct PoseJob<'a> {
    pub ctx: UafEvalContext<'a>,
    pub instance: &'a mut UafInstance,
    pub skeleton: &'a SkeletonAsset,
    pub binding: &'a SkeletonBankBinding,
    pub stack: &'a TraitStack,
    pub interval: f32,
    pub reset: bool,
    /// Per-actor override requiring full skeleton FK (e.g. `BoneCollider` or `AssemblyComponent`)
    /// without forcing sibling actors on the same skeleton out of reduced skeletal LOD.
    pub force_full_skeleton: bool,
    /// Per-actor skeletal bone LOD tier (`0` = full required skeleton, `>= 1` = distant
    /// core-silhouette plan pruning depth >= 3 extremities and distant IK).
    pub bone_lod: u8,
    /// When the Mover is inactive, fixed-step graphs display their last
    /// committed endpoint without advancing their clock or contact history.
    pub mover_active: bool,
}

struct PoseWorker {
    model: Vec<Mat4>,
    blended: CompactPose,
    vm: EvaluationVm,
}

thread_local! {
    static WORKER: RefCell<PoseWorker> = RefCell::new(PoseWorker {
        model: Vec::new(),
        blended: CompactPose::identity(0),
        vm: EvaluationVm::default(),
    });
}

pub(super) fn evaluate(
    stack: &TraitStack,
    ctx: &UafEvalContext,
    inst: &mut UafInstance,
) -> RootMotionDelta {
    WORKER.with_borrow_mut(|worker| worker.vm.evaluate(stack, ctx, inst))
}

/// Run disjoint pose jobs with reusable scratch per worker. Pose interpolation is
/// in joint space before forward kinematics so rotations remain orthonormal.
/// Returns only graph evaluations performed by this call. Fixed-step graphs
/// already performed their work in the movement pass, even if not displayed.
pub fn evaluate_pose_jobs(pool: &WorkerPool, jobs: &mut [PoseJob<'_>]) -> usize {
    let grain = jobs.len().div_ceil(pool.total_slots() * 2).max(4);
    pool.count_chunks_mut_with_priority(engine_jobs::JobPriority::Normal, jobs, grain, |batch| {
        WORKER.with_borrow_mut(|worker| batch.iter_mut().map(|job| worker.run(job)).sum())
    })
}

impl PoseJob<'_> {
    /// Evaluate every actor's graph, then group steady locomotion by the
    /// displayed half-frame. A follower skips only FK and palette baking.
    /// `publish` runs in input order before palettes change and receives the
    /// earlier leader index for each follower, or `None` for private solves.
    pub fn evaluate_crowd(
        pool: &WorkerPool,
        jobs: &mut [Self],
        mut publish: impl FnMut(usize, &Self, Option<usize>),
    ) -> usize {
        if jobs.len() < 2 {
            if let Some(job) = jobs.first() {
                publish(0, job, None);
            }
            return evaluate_pose_jobs(pool, jobs);
        }
        let grain = jobs.len().div_ceil(pool.total_slots() * 2).max(4);
        let priority = engine_jobs::JobPriority::Normal;
        let evaluations = pool.count_chunks_mut_with_priority(priority, jobs, grain, |batch| {
            WORKER.with_borrow_mut(|worker| batch.iter_mut().map(|job| worker.advance(job)).sum())
        });
        let mut leaders = std::collections::HashMap::new();
        let mut solves = Vec::with_capacity(jobs.len());
        let mut aliases = Vec::new();
        for (index, job) in jobs.iter_mut().enumerate() {
            let leader = job.shared_phase().and_then(|phase| {
                // Binding identity is local to this batch. Hash order never
                // determines a winner or escapes into the snapshot.
                let key = (
                    std::ptr::from_ref(job.binding),
                    std::ptr::from_ref(job.ctx.bank),
                    job.bone_lod,
                    phase,
                    job.instance.mirrored,
                );
                let first = *leaders.entry(key).or_insert(index);
                (first != index).then_some(first)
            });
            publish(index, job, leader);
            if let Some(first) = leader {
                aliases.push((index, first));
            } else {
                solves.push(job);
            }
        }
        pool.count_chunks_mut_with_priority(priority, &mut solves, grain, |batch| {
            WORKER.with_borrow_mut(|worker| {
                for job in batch {
                    worker.solve(job);
                }
            });
            0
        });
        for (index, first) in aliases {
            let (prior, tail) = jobs.split_at_mut(index);
            let source = &*prior[first].instance;
            let dst = &mut *tail[0].instance;
            // A pause, a new socket or a leader despawn can happen before
            // another solve. Preserve the displayed pose and its exact LOD
            // without replacing the follower's own interpolation endpoints.
            dst.palette.clone_from(&source.palette);
            dst.cadence.plan.clone_from(&source.cadence.plan);
            dst.solved_joints = 0;
            dst.contacts = Default::default();
        }
        evaluations
    }

    fn shared_phase(&self) -> Option<(usize, usize)> {
        let actor = &*self.instance;
        let bank = self.ctx.bank;
        let sample = actor.current_sample;
        if self.reset
            || self.force_full_skeleton
            || self.bone_lod == 0
            || actor.simulation.is_some()
            || actor.upper_body_overlay
            || !self.ctx.warp_targets.is_empty()
            || actor.history.scope() != crate::HistoryScope::Disabled
            || actor.interaction_align.is_some_and(|t| t.active)
            || actor.pending_event_tag.is_some()
            || actor.graph.hit_weight > 0.
            || actor.graph.transition_weight(bank) < 1.
            || actor.hermite_elapsed_s < actor.hermite_duration_s
            || !matches!(
                actor.graph.state,
                AnimState::IDLE | AnimState::WALK | AnimState::RUN
            )
            || !self.ctx.physics.grounded
            || self.ctx.physics.ground_height_offset.abs() > 1e-4
            || self.ctx.physics.motion.is_some()
            || self.ctx.physics.traversal.is_some()
            || !bank.graph.builtin_locomotion
            || !bank.is_looped(sample)
        {
            return None;
        }
        let clip = bank.clip_range_of(sample);
        if !actor.desired_clip_range.as_ref()?.contains(&sample) {
            return None;
        }
        let offset = actor.display_age_s() * bank.fps * actor.playback_speed.clamp(0.45, 1.85);
        let phase = (sample - clip.start) as f32 + actor.sample_fraction - offset;
        let half = (phase.rem_euclid(clip.len() as f32) * 2.).round() as usize;
        Some((clip.start, half % (clip.len() * 2)))
    }
}

impl UafInstance {
    /// Independent of local FK work, including when a shared palette was displayed.
    pub fn displayed_joint_count(&self) -> usize {
        if self.palette.is_empty() {
            return 0;
        }
        self.cadence
            .plan
            .as_ref()
            .map_or(self.palette.len(), |plan| plan.joints.len())
    }

    /// Age of the pose interpolated for display relative to the actor clock.
    /// This excludes time spent asleep, simulation interpolation and GPU delay.
    pub fn display_age_s(&self) -> f32 {
        let rate = &self.cadence;
        rate.elapsed + rate.sample_span * (1. - rate.alpha)
    }

    pub(crate) fn release_foot_locks(&mut self) {
        self.foot_lock_world = [None; 2];
        self.foot_lock_blend = [0.; 2];
    }

    /// A teleport can arrive while the pose worker is suspended. Keep the
    /// displayed local pose, but never reuse the old world's contact anchors
    /// or interpolate across the discontinuity when evaluation resumes.
    pub fn reset_frozen_history(&mut self) {
        self.history.clear();
        self.invalidate_cadence();
        self.release_foot_locks();
        self.contacts = Default::default();
    }

    /// Reset cadence interpolation state (used when an actor aliases a crowd leader's
    /// palette so leaving aliasing never interpolates against a stale `prev_pose`).
    #[inline]
    pub fn invalidate_cadence(&mut self) {
        self.cadence.invalidate();
    }

    /// A newly bound mesh or socket may need a branch previously omitted on
    /// a sleeping actor. It must not cause a time step, notification or re-IK.
    pub fn needs_display_refresh(&self, binding: &SkeletonBankBinding) -> bool {
        self.needs_display_refresh_for(binding, false)
    }

    pub fn needs_display_refresh_for(
        &self,
        binding: &SkeletonBankBinding,
        force_full: bool,
    ) -> bool {
        self.cadence.plan.as_ref().is_some_and(|old| {
            force_full
                || binding
                    .required_joints()
                    .is_none_or(|next| next.iter().any(|j| old.joints.binary_search(j).is_err()))
        })
    }

    /// Complete the frozen palette from the original interpolation endpoints.
    /// The retained parent already includes its last displayed IK correction.
    pub fn complete_display(&mut self, skeleton: &SkeletonAsset, binding: &SkeletonBankBinding) {
        let count = skeleton.joint_names.len();
        if self.palette.len() != count || binding.joint_to_bank_bone.len() != count {
            return;
        }
        let Some(old) = self.cadence.plan.take() else {
            return;
        };
        WORKER.with_borrow_mut(|worker| {
            let pose = display_pose(
                &mut worker.blended,
                &self.prev_pose,
                &self.current_pose,
                self.cadence.alpha,
                None,
            );
            let global = &mut worker.model;
            global.resize(count, Mat4::IDENTITY);
            for &j in &old.joints {
                global[j] = self.palette[j] * binding.bind_model[j];
            }
            for &(j, _) in &old.inherited {
                let local = local_matrix(skeleton, binding, pose, j);
                global[j] = match skeleton.parents[j] {
                    Some(p) if (p as usize) < j => global[p as usize] * local,
                    _ => local,
                };
                self.palette[j] = global[j] * skeleton.inverse_bind_matrices[j];
            }
        });
        self.solved_joints = count;
    }
}

impl PoseWorker {
    fn advance_display(&mut self, task: &mut PoseJob<'_>) -> (usize, f32) {
        let inst = &mut *task.instance;
        let count = task.skeleton.joint_names.len();
        let resized = inst.palette.len() != count;
        if resized {
            inst.history.clear();
        }
        if resized || task.reset {
            inst.release_foot_locks();
        }
        let graph = task.ctx.bank.graph.evaluation();
        let stage = graph.history;
        inst.history.prepare(
            stage,
            graph.instance_history_scope(inst, task.ctx.bank.matching_needs_feet()),
            task.binding,
            count,
        );
        let was_hit = inst.graph.hit_weight > 0.;
        let pre_active_blend = inst.graph.transition_weight(task.ctx.bank) < 1.
            || was_hit
            || inst.graph.state == AnimState::LAND;
        if !task.reset
            && !resized
            && !pre_active_blend
            && inst.cadence.will_skip_steady(&task.ctx, task.interval)
            && graph.try_advance_throttled_steady_state(&task.ctx, inst)
        {
            let (step, alpha) =
                inst.cadence
                    .tick(task.ctx.dt, task.interval, inst.entity.index, false);
            debug_assert!(step.is_none());
            return (0, alpha);
        }
        let changed = task.stack.update(&task.ctx, inst);
        inst.cadence.record_inputs(&task.ctx);
        // A one-shot refresh must not change the configured interval:
        // otherwise returning to it would force a second refresh next tick.
        // A throttled actor must also publish the first neutral frame after a hit.
        let active_blend = inst.graph.transition_weight(task.ctx.bank) < 1.
            || was_hit
            || inst.graph.hit_weight > 0.
            || inst.graph.state == AnimState::LAND;
        let (step, alpha) = inst.cadence.tick(
            task.ctx.dt,
            task.interval,
            inst.entity.index,
            changed || active_blend || task.reset || resized,
        );
        if let Some(delta) = step {
            let eval = UafEvalContext {
                dt: delta,
                ..task.ctx
            };
            self.vm.evaluate(task.stack, &eval, inst);
        }
        (usize::from(step.is_some()), alpha)
    }
    fn run(&mut self, task: &mut PoseJob<'_>) -> usize {
        let evaluations = self.advance(task);
        self.solve(task);
        evaluations
    }
    fn advance(&mut self, task: &mut PoseJob<'_>) -> usize {
        let (evaluations, alpha) = if let Some(simulation) = task.instance.simulation() {
            // Only an active Mover owns a live interpolation clock. When
            // the Mover sleeps the world transform is already at its endpoint.
            (
                0,
                if task.mover_active {
                    simulation.display_alpha()
                } else {
                    1.
                },
            )
        } else {
            self.advance_display(task)
        };
        task.instance.cadence.alpha = alpha;
        evaluations
    }
    fn solve(&mut self, task: &mut PoseJob<'_>) {
        let inst = &mut *task.instance;
        let count = task.skeleton.joint_names.len();
        let plan = (!task.force_full_skeleton && inst.history.scope() != crate::HistoryScope::Full)
            .then(|| {
                if task.bone_lod > 0 && task.binding.distant_lod.is_some() {
                    task.binding.distant_lod.as_ref()
                } else {
                    task.binding.lod.as_ref()
                }
            })
            .flatten();
        let lod = plan.map(AsRef::as_ref);
        inst.solved_joints = lod.map_or(count, |plan| plan.joints.len());
        match (&inst.cadence.plan, plan) {
            (None, None) => {}
            (Some(old), Some(next)) if Arc::ptr_eq(old, next) => {}
            _ => inst.cadence.plan = plan.cloned(),
        }
        let pose = display_pose(
            &mut self.blended,
            &inst.prev_pose,
            &inst.current_pose,
            inst.cadence.alpha,
            lod,
        );
        // Only simulated actors need a disposable copy at presentation.
        // Ordinary jobs own the locks and can update them in place.
        let mut display_locks;
        let (locks, history) = if inst.simulation().is_some() {
            display_locks = inst.foot_lock_world;
            (&mut display_locks, None)
        } else {
            (&mut inst.foot_lock_world, Some(&mut inst.history))
        };
        let model = &mut self.model;
        model.resize(count, Mat4::IDENTITY);
        let rig = crate::StepRig {
            skeleton: task.skeleton,
            binding: task.binding,
        };
        inst.contacts = PoseAssembly {
            ctx: &task.ctx,
            rig,
            pose,
            lod,
            locks,
            blend: inst.foot_lock_blend,
            history,
        }
        .solve(model);
        inst.palette.resize(count, Mat4::IDENTITY);
        skin_palette(task.skeleton, model, &mut inst.palette, lod);
    }
}

/// One solve for the current simulation pose (when history/IK needs it) or
/// for the interpolated display pose. Only the owner of time mutates anchors.
struct PoseAssembly<'a> {
    ctx: &'a UafEvalContext<'a>,
    rig: crate::StepRig<'a>,
    pose: &'a CompactPose,
    lod: Option<&'a JointPlan>,
    locks: &'a mut [Option<glam::DVec3>; 2],
    blend: [f32; 2],
    history: Option<&'a mut crate::PoseHistory>,
}
impl PoseAssembly<'_> {
    fn solve(mut self, global: &mut [Mat4]) -> crate::ContactReport {
        let ctx = self.ctx;
        forward_kinematics(
            self.rig.skeleton,
            self.rig.binding,
            self.pose,
            global,
            self.lod,
        );
        if let Some(history) = self.history.as_mut() {
            let (rec_off, rec_rot) = history.tick_root_recovery(ctx.dt);
            if rec_off != glam::Vec3::ZERO || rec_rot != glam::Quat::IDENTITY {
                let corr = Mat4::from_rotation_translation(rec_rot, rec_off);
                for m in global.iter_mut() {
                    *m = corr * *m;
                }
            }
            if let Some(plan) = self.lod
                && history.scope() == crate::HistoryScope::Feet
            {
                // A distant ankle inherits its retained ancestor's skin transform. Its
                // unsolved model slot may still contain another actor's worker scratch.
                for ankle in self.rig.binding.ankles_left_right.into_iter().flatten() {
                    if let Ok(i) = plan.inherited.binary_search_by_key(&ankle, |&(j, _)| j) {
                        let parent = plan.inherited[i].1;
                        let skin = global[parent] * self.rig.skeleton.inverse_bind_matrices[parent];
                        global[ankle] = skin * self.rig.binding.bind_model[ankle];
                    }
                }
            }
        }
        let mount = ctx.world_rot.inverse() * ctx.mesh_to_world;
        let stage = ctx.bank.graph.evaluation().history;
        if stage == PoseStage::Evaluated
            && let Some(history) = self.history.as_mut()
        {
            history.record(ctx.dt, mount, global);
        }
        let gates = self.pose.values.contact_weights();
        let rig = self.lod.map_or(&self.rig.binding.full_body, |p| &p.rig);
        let contacts = match (&ctx.physics.traversal, rig) {
            (Some(action), Some(rig)) => {
                let weights = ctx.bank.graph.contact_weights(action);
                rig.solve(
                    global,
                    action,
                    std::array::from_fn(|i| weights[i] * gates[i]),
                )
            }
            (None, Some(rig)) if self.blend != [0.; 2] => {
                rig.plant_feet(
                    global,
                    ctx.world_pos,
                    ctx.mesh_to_world,
                    ctx.world_rot * glam::Vec3::Z,
                    self.locks,
                    std::array::from_fn(|i| self.blend[i] * gates[i + 2]),
                );
                Default::default()
            }
            _ => Default::default(),
        };
        if stage != PoseStage::Evaluated
            && let Some(history) = self.history
        {
            history.record(ctx.dt, mount, global);
        }
        contacts
    }
}

pub(crate) fn evaluate_simulation(
    stack: &TraitStack,
    ctx: &UafEvalContext,
    inst: &mut UafInstance,
    rig: Option<crate::StepRig>,
) {
    WORKER.with_borrow_mut(|worker| {
        worker.vm.evaluate(stack, ctx, inst);
        let Some(rig) = rig else {
            return;
        };
        if inst.history.scope() == crate::HistoryScope::Disabled
            && inst.foot_lock_blend == [0.; 2]
            && ctx.physics.traversal.is_none()
        {
            return;
        }
        let model = &mut worker.model;
        model.resize(rig.skeleton.joint_names.len(), Mat4::IDENTITY);
        // Fixed history is independent of display LOD and consumer order.
        inst.contacts = PoseAssembly {
            ctx,
            rig,
            pose: &inst.current_pose,
            lod: None,
            locks: &mut inst.foot_lock_world,
            blend: inst.foot_lock_blend,
            history: Some(&mut inst.history),
        }
        .solve(model);
    });
}

#[cfg(test)]
mod tests;
