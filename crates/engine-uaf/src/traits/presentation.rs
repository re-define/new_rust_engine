//! Pose cadence, worker-local scratch and publication of display-space skin matrices.
use super::{CompactPose, TraitStack, UafEvalContext, UafInstance};
use crate::motion_bank::lod::JointPlan;
use crate::{AnimState, PoseStage, SkeletonBankBinding, program::EvaluationVm};
use engine_assets::SkeletonAsset;
use engine_core::motion::RootMotionDelta;
use engine_jobs::WorkerPool;
use glam::Mat4;
use std::{cell::RefCell, sync::Arc};

/// Bake a pose without contact constraints, reusing the caller's model-space scratch.
pub fn bake_skin_matrices_bound(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
    out: &mut [Mat4],
) {
    let n = skeleton
        .joint_names
        .len()
        .min(out.len())
        .min(global_scratch.len());
    let model = &mut global_scratch[..n];
    let lod = binding
        .lod
        .as_deref()
        .filter(|_| n == skeleton.joint_names.len());
    forward_kinematics(skeleton, binding, pose, model, lod);
    skin_palette(skeleton, model, out, lod);
}

/// Shortest-arc normalized linear interpolation between two unit quaternions (`nlerp`).
/// Aligns hemisphere (`dot < 0`) and normalizes so `Mat4::from_scale_rotation_translation`
/// never receives a shrunken non-unit quaternion on throttled interpolation frames.
#[inline]
fn nlerp_shortest(a: glam::Quat, b: glam::Quat, alpha: f32) -> glam::Quat {
    let target = if a.dot(b) < 0.0 { -b } else { b };
    let q = a.lerp(target, alpha);
    if q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        a.normalize()
    }
}

#[inline]
fn local_matrix(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    j: usize,
) -> Mat4 {
    let hip_j = binding.hip_joint_idx;
    let bind_local = skeleton.bind_local_transforms[j];
    if let Some(b_idx) = binding.joint_to_bank_bone.get(j).copied().flatten()
        && let Some(&anim_q) = pose.rotations.get(b_idx as usize)
    {
        let (mut s, target_bind_t) = binding.bind_trs[j];
        let source_bind_t = binding
            .source_bind_translations
            .get(j)
            .copied()
            .unwrap_or(target_bind_t);
        let mode = binding
            .retarget_modes
            .get(j)
            .copied()
            .unwrap_or(crate::TranslationRetargetMode::Skeleton);
        let mut authored_t = source_bind_t;
        let mut additive_offset = glam::Vec3::ZERO;
        if let Some((offset, scale)) = pose.values.transform(b_idx as usize) {
            s *= scale;
            additive_offset = offset;
            authored_t += offset;
        }
        let mut hip_delta = glam::Vec3::ZERO;
        if hip_j == Some(j) {
            // Use the rig's own hip height for long vertical offsets (slides and climbs).
            // A constant 25 cm limit left low poses visibly floating above the ground.
            let limit = source_bind_t.length().max(target_bind_t.length()).max(0.35);
            hip_delta = pose.hip.clamp_length_max(limit);
            authored_t += hip_delta;
        }
        let t = match mode {
            crate::TranslationRetargetMode::Skeleton => {
                // Keep target skeleton bind proportions while preserving explicit hip / additive channels.
                target_bind_t + additive_offset + hip_delta
            }
            crate::TranslationRetargetMode::AnimationScaled
            | crate::TranslationRetargetMode::OrientAndScale
                if source_bind_t.length_squared() <= 1e-10 =>
            {
                target_bind_t + (authored_t - source_bind_t)
            }
            other => other.apply(authored_t, source_bind_t, target_bind_t),
        };
        Mat4::from_scale_rotation_translation(s, anim_q, t)
    } else {
        bind_local
    }
}

fn forward_kinematics(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
    lod: Option<&JointPlan>,
) {
    let count = global_scratch.len();
    let mut solve = |j: usize| {
        let local = local_matrix(skeleton, binding, pose, j);
        global_scratch[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_scratch[p as usize] * local,
            _ => local,
        };
    };
    if let Some(lod) = lod {
        for &j in &lod.joints {
            solve(j);
        }
    } else {
        (0..count).for_each(solve);
    }
}

fn skin_palette(
    skeleton: &SkeletonAsset,
    model: &[Mat4],
    out: &mut [Mat4],
    lod: Option<&JointPlan>,
) {
    if let Some(plan) = lod {
        for &j in &plan.joints {
            out[j] = model[j] * skeleton.inverse_bind_matrices[j];
        }
        // Bind-relative motion of an omitted chain is exactly the skin
        // transform of its retained ancestor. Never expose worker scratch.
        for &(j, parent) in &plan.inherited {
            out[j] = out[parent];
        }
        return;
    }
    for ((matrix, global), inverse) in out
        .iter_mut()
        .zip(model)
        .zip(&skeleton.inverse_bind_matrices)
    {
        *matrix = *global * *inverse;
    }
}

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
    fn will_skip_steady(&self, ctx: &UafEvalContext, interval: f32) -> bool {
        self.warm
            && self.steady_valid
            && interval > 0.0
            && ctx.dt < interval
            && (self.interval - interval).abs() <= 1e-6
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
        self.elapsed += dt;
        self.until_next -= dt;
        let prev_interval = self.interval;
        let hard_reset = force || interval <= 0. || dt >= interval;
        let tier_changed = (interval - prev_interval).abs() > 1e-6;
        // Switching smoothly between two throttled tiers (e.g. 30 Hz <-> 15 Hz) while
        // already warm preserves interpolation continuity instead of snapping alpha to 1.0.
        let smooth_tier_shift = !hard_reset && tier_changed && self.warm && prev_interval > 0.;
        let reset = hard_reset || (tier_changed && !smooth_tier_shift);
        self.interval = interval;
        if smooth_tier_shift {
            self.until_next = self.until_next.min(interval);
        }
        if reset || self.until_next <= 0. {
            let delta = std::mem::take(&mut self.elapsed);
            self.sample_span = delta.max(interval);
            self.until_next = if reset {
                // Use the entire period, not its last half. A multiplicative
                // permutation also disperses IDs spaced by a mesh-part count.
                // Center the bins so zero never issues a second immediate tick.
                let bin = id.wrapping_mul(0x9e37_79b1) >> 16;
                interval * ((bin as f32 + 0.5) / 65536.)
            } else {
                // Carry fractional overshoot at non-integral display rates.
                self.until_next + interval
            };
            self.warm = !reset;
            (Some(delta), if self.warm { 0. } else { 1. })
        } else {
            let span = if self.sample_span > 1e-6 {
                self.sample_span.min(interval)
            } else {
                interval
            };
            (
                None,
                if self.warm && span > 1e-6 {
                    (self.elapsed / span).clamp(0., 1.)
                } else {
                    1.
                },
            )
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
    /// Whether this actor's fixed-step `Mover` actually ran this frame. When `false`, fixed-step
    /// UAF actors in the animation-only ring fall back to display advancement instead of freezing.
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

fn display_pose<'a>(
    blended: &'a mut CompactPose,
    previous: &'a CompactPose,
    current: &'a CompactPose,
    alpha: f32,
    lod: Option<&JointPlan>,
) -> &'a CompactPose {
    if alpha >= 1.0 {
        current
    } else {
        blended.hip = previous.hip.lerp(current.hip, alpha);
        blended.values.clone_from(&current.values);
        blended
            .values
            .interpolate(&previous.values, |_| alpha, false);
        if let Some(plan) = lod {
            let from = &previous.rotations;
            let to = &current.rotations;
            blended.rotations.resize(to.len(), glam::Quat::IDENTITY);
            for &channel in &plan.channels {
                blended.rotations[channel] = nlerp_shortest(from[channel], to[channel], alpha);
            }
        } else {
            blended.rotations.clear();
            blended.rotations.extend(
                previous
                    .rotations
                    .iter()
                    .zip(&current.rotations)
                    .map(|(from, to)| nlerp_shortest(*from, *to, alpha)),
            );
        }
        &*blended
    }
}

impl UafInstance {
    /// Age of the pose interpolated for display relative to the actor clock.
    /// This excludes time spent asleep, simulation interpolation and GPU delay.
    pub fn display_age_s(&self) -> f32 {
        let rate = &self.cadence;
        rate.elapsed + rate.sample_span * (1. - rate.alpha)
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
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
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
        let simulated_active = task.instance.simulation().is_some() && task.mover_active;
        let (evaluations, alpha) = if simulated_active {
            (0, task.instance.simulation().unwrap().display_alpha())
        } else {
            self.advance_display(task)
        };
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
        inst.cadence.alpha = alpha;
        match (&inst.cadence.plan, plan) {
            (None, None) => {}
            (Some(old), Some(next)) if Arc::ptr_eq(old, next) => {}
            _ => inst.cadence.plan = plan.cloned(),
        }
        let pose = display_pose(
            &mut self.blended,
            &inst.prev_pose,
            &inst.current_pose,
            alpha,
            lod,
        );
        // Only simulated actors need a disposable copy at presentation.
        // Ordinary jobs own the locks and can update them in place.
        let mut display_locks;
        let (locks, history) = if simulated_active {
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
        evaluations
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
mod tests {
    use super::*;
    use crate::TranslationRetargetMode;
    use glam::{Quat, Vec3};

    #[test]
    fn display_pose_uses_shortest_arc_unit_nlerp_without_limb_shrinkage() {
        let mut prev = CompactPose::identity(2);
        let mut curr = CompactPose::identity(2);
        // Opposite-hemisphere representation (-q) of a 140-degree swing around Y.
        prev.rotations[0] = Quat::IDENTITY;
        curr.rotations[0] = -Quat::from_rotation_y(140_f32.to_radians());
        prev.rotations[1] = Quat::from_rotation_x(-1.0);
        curr.rotations[1] = -Quat::from_rotation_x(1.0);

        let mut scratch = CompactPose::identity(2);
        let mid = display_pose(&mut scratch, &prev, &curr, 0.5, None);
        for (i, &q) in mid.rotations.iter().enumerate() {
            assert!(
                (q.length() - 1.0).abs() < 1e-5,
                "joint {i} quaternion must stay unit length, got {}",
                q.length()
            );
        }
        // Midpoint of 0 -> 140 deg along shortest arc must be 70 deg (NOT 110 deg long way!).
        let expected = Quat::from_rotation_y(70_f32.to_radians());
        assert!(
            mid.rotations[0].angle_between(expected) < 1e-4,
            "expected shortest-arc midpoint ~70 deg, got {:.2} deg",
            mid.rotations[0].angle_between(Quat::IDENTITY).to_degrees()
        );
        let m = Mat4::from_scale_rotation_translation(Vec3::ONE, mid.rotations[0], Vec3::ZERO);
        let det = glam::Mat3::from_mat4(m).determinant();
        assert!(
            (det - 1.0).abs() < 1e-4,
            "rotation matrix determinant must stay 1.0 (no shrinkage), got {det}"
        );
    }

    #[test]
    fn five_mode_translation_retargeting_is_applied_in_fk_local_matrix() {
        let dir = crate::test_motion::directory();
        let mut bank = crate::MotionBank::load_from_dir(dir.path()).unwrap();
        let bone_names: Vec<String> = bank.bone_names.iter().take(5).cloned().collect();
        bank.bind_translations = vec![Vec3::new(0.0, 1.0, 0.0); bank.bone_names.len()];

        let skeleton = SkeletonAsset {
            name: "tall_rig".into(),
            joint_names: bone_names,
            parents: vec![None, Some(0), Some(1), Some(2), Some(3)],
            inverse_bind_matrices: vec![Mat4::IDENTITY; 5],
            bind_local_transforms: vec![
                Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
                Mat4::from_translation(Vec3::new(0.0, 2.0, 0.0)),
                Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
                Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)),
                Mat4::from_translation(Vec3::new(1.5, 0.0, 0.0)),
            ],
        };
        let mut binding = SkeletonBankBinding::build(&skeleton, &bank);
        binding.hip_joint_idx = Some(1);
        binding.set_retarget_mode(0, TranslationRetargetMode::Skeleton);
        binding.set_retarget_mode(1, TranslationRetargetMode::AnimationScaled);
        binding.set_retarget_mode(2, TranslationRetargetMode::Animation);
        binding.set_retarget_mode(3, TranslationRetargetMode::AnimationRelative);
        binding.set_retarget_mode(4, TranslationRetargetMode::OrientAndScale);

        let mut pose = CompactPose::identity(bank.bone_names.len());
        pose.hip = Vec3::new(0.2, 0.3, 0.0);

        let t0 = local_matrix(&skeleton, &binding, &pose, 0).w_axis.truncate();
        let t1 = local_matrix(&skeleton, &binding, &pose, 1).w_axis.truncate();
        let t2 = local_matrix(&skeleton, &binding, &pose, 2).w_axis.truncate();
        let t3 = local_matrix(&skeleton, &binding, &pose, 3).w_axis.truncate();
        let t4 = local_matrix(&skeleton, &binding, &pose, 4).w_axis.truncate();

        assert!(t0.abs_diff_eq(Vec3::new(0.0, 1.5, 0.0), 1e-5));
        // AnimationScaled: authored = (0,1,0) + (0.2,0.3,0) = (0.2,1.3,0); tgt/src = 2.0 -> (0.4, 2.6, 0).
        assert!(t1.abs_diff_eq(Vec3::new(0.4, 2.6, 0.0), 1e-5));
        // Animation: uses source bind directly (0,1,0).
        assert!(t2.abs_diff_eq(Vec3::new(0.0, 1.0, 0.0), 1e-5));
        // AnimationRelative: target + (authored - source) = (0,1.5,0).
        assert!(t3.abs_diff_eq(Vec3::new(0.0, 1.5, 0.0), 1e-5));
        // OrientAndScale: source (0,1,0) rotated to target (1.5,0,0) and scaled by 1.5 -> (1.5,0,0).
        assert!(t4.abs_diff_eq(Vec3::new(1.5, 0.0, 0.0), 1e-4));
    }
}
