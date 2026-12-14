//! Per-actor motion matching, inertialization, IK and parallel pose presentation.
//! The graph compiler and task interpreter live in `crate::program`.

use crate::motion_bank::{Feature24, MotionBank, SkeletonBankBinding};
use crate::program::{EvaluationStats, EvaluationVm};
use crate::warping::{MotionWarpingTrait, WarpTarget};
use engine_assets::SkeletonAsset;
use engine_core::EntityId;
use engine_jobs::WorkerPool;
use engine_mover::{RootMotionDelta, TrajectoryPrediction};
use glam::{DVec3, Mat4, Quat, Vec3};

/// Current Mover state plus contacts from the last completed physics step.
#[derive(Clone, Copy, Debug, Default)]
pub struct PhysicsAnimFeedback {
    pub grounded: bool,
    pub landed: bool,
    pub jumps: u8,
    pub jump_speed: f32,
    pub traversal: Option<crate::TraversalPose>,
    pub traversal_root: RootMotionDelta,
    pub slide_phase: Option<f32>,
    pub dashing: bool,
    pub landing_speed: f32,
    pub ground_height_offset: f32,
    /// Peak of the per-step sums. None at the end means no solver tick was observed.
    pub impact_impulse: f32,
    pub impact_end: Option<f32>,
    pub velocity: Vec3,
}

/// Strict read-only UAF Data Interface contract (zero direct Entity/World coupling).
pub struct UafEvalContext<'a> {
    pub dt: f32,
    pub world_pos: DVec3,
    /// Mover orientation used for root motion and warping.
    pub world_rot: Quat,
    /// Display orientation including the authored skeleton mount.
    pub mesh_to_world: Quat,
    pub trajectory: TrajectoryPrediction,
    pub warp_targets: &'a [WarpTarget],
    pub physics: PhysicsAnimFeedback,
    pub bank: &'a MotionBank,
    /// Bind-pose leg lengths `[[r_upper, r_lower], [l_upper, l_lower]]` derived from `SkeletonBankBinding`.
    pub leg_bone_lengths: [[f32; 2]; 2],
}

#[derive(Clone, Debug)]
pub struct CompactPose {
    pub hip: Vec3,
    pub rotations: Vec<Quat>,
}

impl CompactPose {
    pub(crate) fn copy_from(&mut self, other: &Self) {
        self.hip = other.hip;
        self.rotations.clone_from(&other.rotations);
    }

    pub fn identity(bone_count: usize) -> Self {
        Self {
            hip: Vec3::new(0.0, 0.9, 0.0),
            rotations: vec![Quat::IDENTITY; bone_count],
        }
    }
}

/// Persistent per-entity UAF evaluation memory (owned per active near-chunk character).
#[derive(Clone, Debug)]
pub struct UafInstance {
    pub graph: crate::GraphPlayer,
    pub entity: EntityId,
    pub current_sample: usize,
    pub sample_fraction: f32,
    pub search_cooldown_s: f32,
    pub time_since_last_jump_s: f32,
    pub clip_time_s: f32,
    pub upper_body_overlay: bool,
    pub mirrored: bool,
    pub phase_offset: f32,
    /// Optional action-family sample range constraining KD-Tree Motion Matching.
    pub desired_clip_range: Option<std::ops::Range<usize>>,
    /// Playback speed multiplier locked to actual planar velocity so feet never slide!
    pub playback_speed: f32,
    pub current_pose: CompactPose,
    /// Previous frame pose + angular velocities for C1 velocity-continuous Cubic Hermite Inertialization!
    pub prev_pose: CompactPose,
    pub prev_dt: f32,
    pub hermite_rot_x0: Vec<Vec3>,
    pub hermite_rot_v0: Vec<Vec3>,
    pub hermite_hip_x0: Vec3,
    pub hermite_hip_v0: Vec3,
    pub hermite_elapsed_s: f32,
    pub hermite_duration_s: f32,
    /// UE5 `PoseReselectHistory`: recently jumped-to sample indices penalized to avoid A<->B thrash.
    pub reselect_history: [usize; 8],
    pub reselect_cursor: usize,
    /// Planted foot world-space anchors `[right, left]` + blend weights for 2-Bone Leg IK foot locking.
    pub foot_lock_world: [Option<DVec3>; 2],
    pub foot_lock_blend: [f32; 2],
    pub last_root_motion: RootMotionDelta,
    pub contacts: crate::ContactReport,
    pub last_search_cost: f32,
    pub last_kd_evaluated: usize,
    pub palette: Vec<Mat4>,
    pub last_evaluation: EvaluationStats,
    pub last_update: crate::UpdateStats,
    pub history: crate::PoseHistory,
    pub(crate) program: crate::program::ProgramState,
    cadence: PoseCadence,
}

impl UafInstance {
    pub fn new(
        entity: EntityId,
        bone_count: usize,
        phase_offset: f32,
        upper_body_overlay: bool,
    ) -> Self {
        Self {
            entity,
            graph: Default::default(),
            current_sample: 0,
            sample_fraction: 0.0,
            search_cooldown_s: 0.0,
            time_since_last_jump_s: 1.0,
            clip_time_s: 0.0,
            upper_body_overlay,
            mirrored: false,
            phase_offset,
            desired_clip_range: None,
            playback_speed: 1.0,
            current_pose: CompactPose::identity(bone_count),
            prev_pose: CompactPose::identity(bone_count),
            prev_dt: 1.0 / 60.0,
            hermite_rot_x0: vec![Vec3::ZERO; bone_count],
            hermite_rot_v0: vec![Vec3::ZERO; bone_count],
            hermite_hip_x0: Vec3::ZERO,
            hermite_hip_v0: Vec3::ZERO,
            hermite_elapsed_s: 1.0,
            hermite_duration_s: 0.22,
            reselect_history: [usize::MAX; 8],
            reselect_cursor: 0,
            foot_lock_world: [None; 2],
            foot_lock_blend: [0.0; 2],
            last_root_motion: RootMotionDelta::default(),
            contacts: Default::default(),
            last_search_cost: 0.0,
            last_kd_evaluated: 0,
            palette: Vec::new(),
            last_evaluation: EvaluationStats::default(),
            last_update: Default::default(),
            history: Default::default(),
            program: Default::default(),
            cadence: PoseCadence::default(),
        }
    }

    pub fn record_reselect(&mut self, sample_idx: usize) {
        self.reselect_history[self.reselect_cursor] = sample_idx;
        self.reselect_cursor = (self.reselect_cursor + 1) % self.reselect_history.len();
        self.time_since_last_jump_s = 0.0;
    }
}

/// Composable UAF Trait interface.
pub trait AnimTrait: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        out_root_motion: &mut RootMotionDelta,
    );
}

/// 1. Motion Matching Trait (Tag/Range-Filtered 24D -> 6D PCA KD-Tree + PoseJumpThresholdTime + PoseReselectHistory).
pub struct MotionMatchingTrait {
    pub search_interval_s: f32,
    pub continuing_pose_bias: f32,
    pub pose_jump_threshold_time_s: f32,
    pub inertialize_duration_s: f32,
}

impl Default for MotionMatchingTrait {
    fn default() -> Self {
        Self {
            search_interval_s: 0.20,
            continuing_pose_bias: 1.25,
            pose_jump_threshold_time_s: 0.18,
            inertialize_duration_s: 0.22,
        }
    }
}

#[inline]
fn quat_delta_axis_angle(from_q: Quat, to_q: Quat) -> Vec3 {
    let mut dq = from_q * to_q.conjugate();
    if dq.w < 0.0 {
        dq = -dq;
    }
    let (axis, angle) = dq.to_axis_angle();
    axis * angle
}

impl MotionMatchingTrait {
    /// Capture C1 position AND angular velocity residuals `(x0, v0)` for UE5 Cubic Hermite Inertialization!
    fn cut_with_hermite_inertialization(
        bank: &MotionBank,
        inst: &mut UafInstance,
        target_idx: usize,
        duration_s: f32,
    ) {
        let target_idx = target_idx.min(bank.poses.len().saturating_sub(1));
        if target_idx == inst.current_sample {
            return;
        }
        let target_pose = &bank.poses[target_idx];
        let next_idx = (target_idx + 1).min(bank.clip_range_of(target_idx).end - 1);
        let target_next = &bank.poses[next_idx];
        let inv_dt = 1.0 / inst.prev_dt.max(1.0 / 120.0);
        let bank_fps = bank.fps.max(1.0);
        let d = duration_s.clamp(0.08, 0.45);

        let n = inst
            .current_pose
            .rotations
            .len()
            .min(target_pose.rotations.len());
        if inst.hermite_rot_x0.len() < n {
            inst.hermite_rot_x0.resize(n, Vec3::ZERO);
            inst.hermite_rot_v0.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let x0 =
                quat_delta_axis_angle(inst.current_pose.rotations[i], target_pose.rotations[i]);
            let src_vel =
                quat_delta_axis_angle(inst.current_pose.rotations[i], inst.prev_pose.rotations[i])
                    * inv_dt;
            let dst_vel = quat_delta_axis_angle(target_next.rotations[i], target_pose.rotations[i])
                * bank_fps;
            // Clamp relative velocity to guarantee zero Cubic Hermite overshoot (`|v0| * D <= 2.5 * |x0|`)
            let rel_v = (src_vel - dst_vel).clamp_length_max((x0.length() * 2.5 / d).max(1.5));
            inst.hermite_rot_x0[i] = x0;
            inst.hermite_rot_v0[i] = rel_v;
        }
        let hip_x0 = inst.current_pose.hip - target_pose.hip;
        let hip_src_v = (inst.current_pose.hip - inst.prev_pose.hip) * inv_dt;
        let hip_dst_v = (target_next.hip - target_pose.hip) * bank_fps;
        inst.hermite_hip_x0 = hip_x0;
        inst.hermite_hip_v0 =
            (hip_src_v - hip_dst_v).clamp_length_max((hip_x0.length() * 2.5 / d).max(0.8));
        inst.hermite_elapsed_s = 0.0;
        inst.hermite_duration_s = d;

        inst.current_sample = target_idx;
        inst.sample_fraction = 0.0;
        inst.record_reselect(target_idx);
    }

    fn spread_initial_sample(
        bank: &MotionBank,
        style_range: &std::ops::Range<usize>,
        phase_offset: f32,
    ) -> usize {
        let max_len = bank.poses.len();
        let start = style_range.start.min(max_len.saturating_sub(1));
        let end = style_range.end.min(max_len);
        let mut safe_windows: Vec<std::ops::Range<usize>> = Vec::new();
        for (cr, _) in bank.clips() {
            let cs = cr.start.max(start);
            let ce = cr.end.min(end);
            if ce <= cs {
                continue;
            }
            let safe_end = ce.saturating_sub(36).max(cs + 1);
            safe_windows.push(cs..safe_end);
        }
        if safe_windows.is_empty() {
            let fallback_end = end.saturating_sub(16).max(start + 1);
            safe_windows.push(start..fallback_end);
        }
        let total_safe: usize = safe_windows
            .iter()
            .map(|w| w.end.saturating_sub(w.start))
            .sum();
        let mut pick = ((phase_offset.abs() * 53.0).round() as usize) % total_safe.max(1);
        for w in &safe_windows {
            let len = w.end.saturating_sub(w.start);
            if pick < len {
                return w.start + pick;
            }
            pick -= len;
        }
        safe_windows[0].start
    }

    fn build_query_feature(
        bank: &MotionBank,
        ctx: &UafEvalContext,
        cur_idx: usize,
        inst: &UafInstance,
    ) -> Feature24 {
        let cur_pose = &bank.poses[cur_idx.min(bank.poses.len() - 1)];
        let mut query: Feature24 = cur_pose.features;
        if let Some(feet) = inst.history.foot_features(inst.mirrored) {
            query[12..].copy_from_slice(&feet);
        }
        for (k, pt) in ctx.trajectory.points.iter().enumerate() {
            query[k * 4] = pt.local_offset.x;
            query[k * 4 + 1] = pt.local_offset.z;
            query[k * 4 + 2] = pt.facing_dir.x;
            query[k * 4 + 3] = pt.facing_dir.z;
        }
        query
    }

    /// Query matching pose inside `style_range` via the 6-D PCA KD-Tree (with `PoseReselectHistory`
    /// and clip-end runway guard), falling back cleanly only if `kd_tree` is absent.
    fn query_in_range(
        bank: &MotionBank,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        style_range: &std::ops::Range<usize>,
        exclude_near: Option<usize>,
    ) -> usize {
        let cur_idx = inst.current_sample.min(bank.poses.len().saturating_sub(1));
        let query = Self::build_query_feature(bank, ctx, cur_idx, inst);
        if let Some(tree) = bank.kd_tree.as_ref() {
            let hit = tree.query_filtered(
                &query,
                &bank.features,
                cur_idx,
                0.0,
                Some(style_range),
                &bank.valid_runway,
                &inst.reselect_history,
                exclude_near,
            );
            inst.last_search_cost = hit.cost;
            inst.last_kd_evaluated = hit.evaluated;
            if style_range.contains(&hit.sample_index) {
                return hit.sample_index;
            }
        }
        // Fallback if kd_tree is absent or style clip is very short
        Self::spread_initial_sample(bank, style_range, inst.phase_offset)
    }
}

impl AnimTrait for MotionMatchingTrait {
    fn name(&self) -> &'static str {
        "UAF::MotionMatchingTrait"
    }

    fn evaluate(&self, ctx: &UafEvalContext, inst: &mut UafInstance, out: &mut RootMotionDelta) {
        self.advance(ctx, inst, out);
        inst.begin_pose(ctx.dt);
        inst.sample_current(ctx.bank);
    }
}

impl MotionMatchingTrait {
    pub(crate) fn background(&self, ctx: &UafEvalContext, inst: &mut UafInstance) {
        inst.clip_time_s += ctx.dt;
        inst.time_since_last_jump_s += ctx.dt;
        inst.search_cooldown_s -= ctx.dt;
        if ctx.bank.poses.is_empty() {
            return;
        }
        let clip = ctx.bank.clip_range_of(inst.current_sample);
        let time = (inst.current_sample - clip.start) as f32
            + inst.sample_fraction
            + ctx.dt * ctx.bank.fps * inst.playback_speed.clamp(0.45, 1.85);
        inst.current_sample = clip.start + (time.floor() as usize % clip.len());
        inst.sample_fraction = time.fract();
    }
    pub(crate) fn advance(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        out_root_motion: &mut RootMotionDelta,
    ) {
        let bank = ctx.bank;
        if bank.poses.is_empty() {
            return;
        }
        let first_tick = inst.clip_time_s == 0.0;
        // 1. Advance playback continuously at 30 Hz * playback_speed along the active clip!
        let clip_range = bank.clip_range_of(inst.current_sample);
        let frame_adv = ctx.dt * bank.fps * inst.playback_speed.clamp(0.45, 1.85);
        inst.sample_fraction += frame_adv;
        let whole = inst.sample_fraction.floor() as usize;
        inst.sample_fraction -= whole as f32;
        if whole > 0 {
            let next = inst.current_sample + whole;
            if next < clip_range.end {
                inst.current_sample = next;
            } else {
                // Reached clip end -> KD-Tree loop match with C1 Cubic Hermite Inertialization!
                let loop_target = if let Some(style_range) = inst.desired_clip_range.clone()
                    && !style_range.is_empty()
                {
                    Self::query_in_range(bank, ctx, inst, &style_range, Some(inst.current_sample))
                } else {
                    clip_range.start
                };
                Self::cut_with_hermite_inertialization(
                    bank,
                    inst,
                    loop_target,
                    self.inertialize_duration_s,
                );
            }
        }
        inst.clip_time_s += ctx.dt;
        inst.search_cooldown_s -= ctx.dt;
        inst.time_since_last_jump_s += ctx.dt;

        // 2. Style-constrained KD-Tree Motion Matching (uses real 6-D PCA KD-Tree + PoseJumpThresholdTime!)
        if let Some(style_range) = inst.desired_clip_range.clone()
            && !style_range.is_empty()
        {
            let outside_style = !style_range.contains(&inst.current_sample);
            if first_tick {
                let target_idx = Self::spread_initial_sample(bank, &style_range, inst.phase_offset);
                inst.current_sample = target_idx;
                inst.sample_fraction = (inst.phase_offset * 13.7).fract().abs();
                inst.last_search_cost = 0.0;
            } else if outside_style
                && inst.time_since_last_jump_s >= self.pose_jump_threshold_time_s * 0.5
            {
                let target_idx = Self::query_in_range(bank, ctx, inst, &style_range, None);
                Self::cut_with_hermite_inertialization(
                    bank,
                    inst,
                    target_idx,
                    self.inertialize_duration_s,
                );
            }
        } else if inst.search_cooldown_s <= 0.0
            && inst.time_since_last_jump_s >= self.pose_jump_threshold_time_s
        {
            // 3. Free-form 24D->6D PCA KD-Tree Motion Matching with PoseReselectHistory
            inst.search_cooldown_s = self.search_interval_s.max(inst.cadence.interval * 4.0);
            let cur_idx = inst.current_sample.min(bank.poses.len() - 1);
            let query = Self::build_query_feature(bank, ctx, cur_idx, inst);
            if let Some(tree) = bank.kd_tree.as_ref() {
                let hit = tree.query_filtered(
                    &query,
                    &bank.features,
                    cur_idx,
                    self.continuing_pose_bias,
                    None,
                    &bank.valid_runway,
                    &inst.reselect_history,
                    None,
                );
                inst.last_search_cost = hit.cost;
                inst.last_kd_evaluated = hit.evaluated;
                let cur_clip = bank.clip_range_of(cur_idx);
                let hit_clip = bank.clip_range_of(hit.sample_index);
                if hit.sample_index != cur_idx && hit_clip != cur_clip {
                    Self::cut_with_hermite_inertialization(
                        bank,
                        inst,
                        hit.sample_index,
                        self.inertialize_duration_s,
                    );
                }
            }
        }

        let pa = &bank.poses[inst.current_sample.min(bank.poses.len() - 1)];
        let vel_x = if inst.mirrored {
            -pa.ground_velocity.x
        } else {
            pa.ground_velocity.x
        };
        let step_local = Vec3::new(vel_x, 0.0, pa.ground_velocity.y) * ctx.dt;
        out_root_motion.translation = ctx.world_rot * step_local;
    }
}

impl UafInstance {
    pub(crate) fn begin_pose(&mut self, dt: f32) {
        // Preserve both historical poses until a cut has consumed their velocity.
        std::mem::swap(&mut self.current_pose, &mut self.prev_pose);
        self.prev_dt = dt.max(1. / 120.);
    }

    pub(crate) fn sample_current(&mut self, bank: &MotionBank) {
        if bank.poses.is_empty() {
            self.current_pose.copy_from(&self.prev_pose);
            return;
        }
        let a = self.current_sample.min(bank.poses.len() - 1);
        let range = bank.clip_range_of(a);
        let b = if a + 1 < range.end {
            a + 1
        } else {
            range.start
        };
        sample_pose(
            bank,
            a,
            b,
            self.sample_fraction.clamp(0., 1.),
            self.mirrored,
            &mut self.current_pose,
        );
    }
}

pub(crate) fn sample_pose(
    bank: &MotionBank,
    a: usize,
    b: usize,
    t: f32,
    mirrored: bool,
    pose: &mut CompactPose,
) {
    let pa = &bank.poses[a];
    let pb = &bank.poses[b];
    pose.hip = pa.hip.lerp(pb.hip, t);
    for (i, dst) in pose.rotations.iter_mut().enumerate() {
        let src = if mirrored {
            bank.mirror_table.paired_bone.get(i).copied().unwrap_or(i)
        } else {
            i
        };
        let (Some(a), Some(b)) = (pa.rotations.get(src), pb.rotations.get(src)) else {
            continue;
        };
        let q = a.slerp(*b, t);
        *dst = if mirrored {
            Quat::from_xyzw(q.x, -q.y, -q.z, q.w).normalize()
        } else {
            q
        };
    }
    if mirrored {
        pose.hip.x = -pose.hip.x;
    }
}

/// 2. Velocity-Continuous Cubic Hermite `FInertialize` Trait:
///    `W_0(u) = 2u^3 - 3u^2 + 1`, `W_1(u) = (u^3 - 2u^2 + u) * D` (`u = t / D`).
pub struct InertializationTrait {
    pub default_duration_s: f32,
}

impl Default for InertializationTrait {
    fn default() -> Self {
        Self {
            default_duration_s: 0.22,
        }
    }
}

impl InertializationTrait {
    #[inline]
    pub fn hermite_weights(elapsed_s: f32, duration_s: f32) -> (f32, f32) {
        let d = duration_s.max(0.02);
        let u = (elapsed_s / d).clamp(0.0, 1.0);
        let u2 = u * u;
        let u3 = u2 * u;
        let w0 = 2.0 * u3 - 3.0 * u2 + 1.0;
        let w1 = (u3 - 2.0 * u2 + u) * d;
        (w0, w1)
    }
}

impl AnimTrait for InertializationTrait {
    fn name(&self) -> &'static str {
        "UAF::CubicHermiteInertializationTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        _out_root_motion: &mut RootMotionDelta,
    ) {
        if self.advance(ctx.dt, inst) {
            self.apply(inst);
        }
    }
}

impl InertializationTrait {
    fn duration(&self, inst: &UafInstance) -> f32 {
        if inst.hermite_duration_s > 0.01 {
            inst.hermite_duration_s
        } else {
            self.default_duration_s
        }
    }

    pub(crate) fn advance(&self, dt: f32, inst: &mut UafInstance) -> bool {
        inst.hermite_elapsed_s += dt;
        inst.hermite_elapsed_s < self.duration(inst)
    }

    pub(crate) fn apply(&self, inst: &mut UafInstance) {
        let (w0, w1) = Self::hermite_weights(inst.hermite_elapsed_s, self.duration(inst));
        let hip_off = inst.hermite_hip_x0 * w0 + inst.hermite_hip_v0 * w1;
        inst.current_pose.hip += hip_off;

        let n = inst
            .current_pose
            .rotations
            .len()
            .min(inst.hermite_rot_x0.len())
            .min(inst.hermite_rot_v0.len());
        for i in 0..n {
            let off = inst.hermite_rot_x0[i] * w0 + inst.hermite_rot_v0[i] * w1;
            let len = off.length();
            if len > 1e-4 {
                inst.current_pose.rotations[i] = (Quat::from_axis_angle(off / len, len)
                    * inst.current_pose.rotations[i])
                    .normalize();
            }
        }
    }
}

/// 3. Motion Warping Trait wrapper inside TraitStack (uses exact precomputed `cumulative_root_xz`!).
pub struct MotionWarpingStackTrait {
    pub warper: MotionWarpingTrait,
}

impl AnimTrait for MotionWarpingStackTrait {
    fn name(&self) -> &'static str {
        "UAF::MotionWarpingTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        out_root_motion: &mut RootMotionDelta,
    ) {
        if ctx.warp_targets.is_empty() || self.warper.windows.is_empty() {
            return;
        }
        let active_rem = self
            .warper
            .windows
            .iter()
            .find(|w| inst.clip_time_s >= w.start_s && inst.clip_time_s <= w.end_s)
            .map(|w| (w.end_s - inst.clip_time_s).max(ctx.dt))
            .unwrap_or(0.35);
        let authored_remaining =
            ctx.bank
                .remaining_authored_travel(inst.current_sample, active_rem, ctx.world_rot);
        *out_root_motion = self.warper.warp_root_motion(
            inst.clip_time_s,
            ctx.dt,
            (ctx.world_pos, ctx.world_rot),
            ctx.warp_targets,
            authored_remaining,
            *out_root_motion,
        );
    }
}

/// 4. Analytic 2-Bone Leg IK + `planted` Foot Locking Trait!
pub struct FootIkTrait;

impl FootIkTrait {
    pub(crate) fn update_locks(ctx: &UafEvalContext, inst: &mut UafInstance, planted: [bool; 2]) {
        for (foot_i, is_planted) in planted.into_iter().enumerate() {
            if is_planted {
                inst.foot_lock_world[foot_i].get_or_insert(ctx.world_pos);
                inst.foot_lock_blend[foot_i] =
                    (inst.foot_lock_blend[foot_i] + ctx.dt * 12.0).min(1.0);
            } else {
                inst.foot_lock_blend[foot_i] =
                    (inst.foot_lock_blend[foot_i] - ctx.dt * 10.0).max(0.0);
                if inst.foot_lock_blend[foot_i] <= 0.01 {
                    inst.foot_lock_world[foot_i] = None;
                }
            }
        }
    }
    /// Law-of-cosines analytic 2-bone knee flexion delta for target leg extension `reach` vs `upper_len + lower_len`.
    #[inline]
    pub fn solve_two_bone_knee_delta(
        upper_len: f32,
        lower_len: f32,
        height_adjust: f32,
    ) -> (f32, f32) {
        let rest_len = (upper_len + lower_len) * 0.96;
        let target_len = (rest_len - height_adjust).clamp(0.25, upper_len + lower_len - 0.01);
        let cos_knee = ((upper_len * upper_len + lower_len * lower_len - target_len * target_len)
            / (2.0 * upper_len * lower_len))
            .clamp(-1.0, 1.0);
        let knee_bend = (std::f32::consts::PI - cos_knee.acos()).clamp(0.0, 1.45);
        let cos_rest = ((upper_len * upper_len + lower_len * lower_len - rest_len * rest_len)
            / (2.0 * upper_len * lower_len))
            .clamp(-1.0, 1.0);
        let rest_bend = std::f32::consts::PI - cos_rest.acos();
        let d_knee = (knee_bend - rest_bend).clamp(-0.42, 0.55);
        let d_thigh = -d_knee * 0.52;
        (d_thigh, d_knee)
    }
}

impl AnimTrait for FootIkTrait {
    fn name(&self) -> &'static str {
        "UAF::TwoBoneFootIkTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        _out_root_motion: &mut RootMotionDelta,
    ) {
        if !ctx.physics.grounded {
            return;
        }
        // The graph drives both chest recoil and knee compression with the
        // same envelope, including render frames with no physics sample.
        let crouch = inst.graph.hit_weight * 0.18;
        let ground_off = ctx.physics.ground_height_offset.clamp(-0.30, 0.30);
        let up = ctx.mesh_to_world.inverse() * Vec3::Y;
        inst.current_pose.hip += up * (ground_off - crouch);

        let [r_thigh, r_knee, l_thigh, l_knee] = ctx.bank.leg_ik_bones;
        let leg_pairs = [(0usize, r_thigh, r_knee), (1usize, l_thigh, l_knee)];

        for (foot_i, thigh_opt, knee_opt) in leg_pairs {
            let lock_w = inst.foot_lock_blend[foot_i];
            let lock_drift = inst.foot_lock_world[foot_i]
                .map(|anchor| ((anchor - ctx.world_pos).length() as f32).min(0.22) * 0.35)
                .unwrap_or(0.0);
            let total_adjust =
                (crouch - ground_off * 0.65 + lock_drift * lock_w).clamp(-0.22, 0.28);
            if total_adjust.abs() > 0.005 {
                let [upper_len, lower_len] = ctx.leg_bone_lengths[foot_i];
                let (d_thigh, d_knee) =
                    Self::solve_two_bone_knee_delta(upper_len, lower_len, total_adjust);
                if let Some(ti) = thigh_opt
                    && ti < inst.current_pose.rotations.len()
                {
                    inst.current_pose.rotations[ti] = (Quat::from_rotation_x(d_thigh)
                        * inst.current_pose.rotations[ti])
                        .normalize();
                }
                if let Some(ki) = knee_opt
                    && ki < inst.current_pose.rotations.len()
                {
                    inst.current_pose.rotations[ki] = (Quat::from_rotation_x(d_knee)
                        * inst.current_pose.rotations[ki])
                        .normalize();
                }
            }
        }
    }
}

/// 5. Data-Driven Upper-Body Overlay Trait (uses `MotionBank::upper_body_mask` resolved by bone name!).
pub struct UpperBodyOverlayTrait;

impl AnimTrait for UpperBodyOverlayTrait {
    fn name(&self) -> &'static str {
        "UAF::UpperBodyOverlayTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        _out_root_motion: &mut RootMotionDelta,
    ) {
        if !inst.upper_body_overlay {
            return;
        }
        let wave = (inst.clip_time_s * 3.0 + inst.phase_offset).sin() * 0.26;
        let mask = &ctx.bank.upper_body_mask.weights;
        let n = inst.current_pose.rotations.len().min(mask.len());
        for (i, &w) in mask.iter().take(n).enumerate() {
            if w <= 1e-3 {
                continue;
            }
            let q_delta = if w >= 0.8 {
                Quat::from_rotation_z(wave * w)
            } else {
                Quat::from_rotation_y(wave * 0.45 * w)
            };
            inst.current_pose.rotations[i] = (q_delta * inst.current_pose.rotations[i]).normalize();
        }
    }
}

/// Shared policies. Stateless pose modifiers and their links are compiled
/// from the bank's evaluation graph, independently of per-actor state.
pub struct TraitStack {
    pub matching: MotionMatchingTrait,
    pub inertialization: InertializationTrait,
    pub warping: MotionWarpingStackTrait,
}

impl TraitStack {
    pub fn default_locomotion(warper: MotionWarpingTrait) -> Self {
        Self {
            matching: MotionMatchingTrait::default(),
            inertialization: InertializationTrait::default(),
            warping: MotionWarpingStackTrait { warper },
        }
    }

    /// Advance state and events once per simulation frame, even at reduced pose rates.
    pub fn update(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> bool {
        ctx.bank.graph.evaluation().update(self, ctx, inst)
    }

    pub fn tick(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> RootMotionDelta {
        self.update(ctx, inst);
        self.evaluate(ctx, inst)
    }

    /// Evaluate an updated instance. Repeated calls do not re-run graph transitions.
    pub fn evaluate(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> RootMotionDelta {
        thread_local! {
            static VM: std::cell::RefCell<EvaluationVm> =
                std::cell::RefCell::new(EvaluationVm::default());
        }
        VM.with(|vm| vm.borrow_mut().evaluate(self, ctx, inst))
    }
}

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
    forward_kinematics(skeleton, binding, pose, model);
    skin_palette(skeleton, model, out);
}

fn forward_kinematics(
    skeleton: &SkeletonAsset,
    binding: &SkeletonBankBinding,
    pose: &CompactPose,
    global_scratch: &mut [Mat4],
) {
    let hip_j = binding.hip_joint_idx;
    for j in 0..global_scratch.len() {
        let bind_local = skeleton.bind_local_transforms[j];
        let local = if let Some(b_idx) = binding.joint_to_bank_bone.get(j).copied().flatten()
            && let Some(&anim_q) = pose.rotations.get(b_idx as usize)
        {
            let (s, mut t) = binding.bind_trs[j];
            if hip_j == Some(j) {
                // Use the rig's own hip height for long vertical offsets (slides and climbs).
                // A constant 25 cm limit left low poses visibly floating above the ground.
                t += pose.hip.clamp_length_max(t.length().max(0.35));
            }
            Mat4::from_scale_rotation_translation(s, anim_q, t)
        } else {
            bind_local
        };
        global_scratch[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_scratch[p as usize] * local,
            _ => local,
        };
    }
}

fn skin_palette(skeleton: &SkeletonAsset, model: &[Mat4], out: &mut [Mat4]) {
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
struct PoseCadence {
    interval: f32,
    elapsed: f32,
    until_next: f32,
    warm: bool,
}

impl PoseCadence {
    fn tick(&mut self, dt: f32, interval: f32, id: u32, force: bool) -> (Option<f32>, f32) {
        self.elapsed += dt;
        self.until_next -= dt;
        let reset = force || interval != self.interval;
        self.interval = interval;
        if reset || interval <= dt || self.until_next <= 0.0 {
            let delta = std::mem::take(&mut self.elapsed);
            self.until_next = if reset {
                interval * (0.5 + 0.5 * (id.wrapping_mul(2654435761) >> 16) as f32 / 65536.)
            } else {
                (self.until_next + interval).max(0.0)
            };
            self.warm = !reset && interval > dt;
            (Some(delta), if self.warm { 0. } else { 1. })
        } else {
            (
                None,
                if self.warm {
                    (self.elapsed / interval).clamp(0., 1.)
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
}

/// Run disjoint pose jobs with reusable scratch per worker. Pose interpolation is
/// in joint space before forward kinematics so rotations remain orthonormal.
pub fn evaluate_pose_jobs(pool: &WorkerPool, jobs: &mut [PoseJob<'_>]) -> usize {
    let grain = jobs.len().div_ceil(pool.total_slots() * 2).max(4);
    pool.count_chunks_mut(jobs, grain, |batch| {
        thread_local! {
            static SCRATCH: std::cell::RefCell<(Vec<Mat4>, CompactPose, EvaluationVm)> =
                std::cell::RefCell::new((Vec::new(), CompactPose::identity(0), EvaluationVm::default()));
        }
        let mut ticks = 0;
        SCRATCH.with(|local| {
            let (global, blended, vm) = &mut *local.borrow_mut();
            for task in batch.iter_mut() {
                let inst = &mut task.instance;
                let count = task.skeleton.joint_names.len();
                if inst.palette.len() != count {
                    inst.history.clear();
                }
                let was_hit = inst.graph.hit_weight > 0.;
                let changed = task.stack.update(&task.ctx, inst);
                // A one-shot refresh must not change the configured interval:
                // otherwise returning to it would force a second refresh next tick.
                let active_blend = inst.graph.transition_weight(task.ctx.bank) < 1.
                    || was_hit // Publish the final neutral pose even on a throttled actor.
                    || inst.graph.hit_weight > 0.
                    || inst.graph.state == crate::AnimState::Land;
                let (step, alpha) = inst.cadence.tick(
                    task.ctx.dt,
                    task.interval,
                    inst.entity.index,
                    changed || active_blend || task.reset || inst.palette.len() != count,
                );
                if let Some(delta) = step {
                    let eval = UafEvalContext { dt: delta, ..task.ctx };
                    vm.evaluate(task.stack, &eval, inst);
                    ticks += 1;
                }
                let pose = if alpha >= 1.0 {
                    &inst.current_pose
                } else {
                    blended.hip = inst.prev_pose.hip.lerp(inst.current_pose.hip, alpha);
                    blended.rotations.clear();
                    blended.rotations.extend(
                        inst.prev_pose
                            .rotations
                            .iter()
                            .zip(&inst.current_pose.rotations)
                            .map(|(from, to)| from.lerp(*to, alpha)),
                    );
                    &*blended
                };
                global.resize(count, Mat4::IDENTITY);
                inst.palette.resize(count, Mat4::IDENTITY);
                forward_kinematics(task.skeleton, task.binding, pose, global);
                let stage = task.ctx.bank.graph.evaluation().history;
                let mount = task.ctx.world_rot.inverse() * task.ctx.mesh_to_world;
                if stage == crate::PoseStage::Evaluated {
                    inst.history.record(stage, task.ctx.dt, mount, task.binding, global);
                }
                inst.contacts = match (&task.ctx.physics.traversal, &task.binding.full_body) {
                    (Some(action), Some(rig)) => {
                        let weights = task.ctx.bank.graph.contact_weights(action);
                        rig.solve(global, action, weights)
                    }
                    _ => Default::default(),
                };
                if stage != crate::PoseStage::Evaluated {
                    inst.history.record(stage, task.ctx.dt, mount, task.binding, global);
                }
                skin_palette(task.skeleton, global, &mut inst.palette);
            }
        });
        ticks
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::warping::{WarpMode, WarpWindow};
    use std::path::Path;

    #[test]
    fn cadence_preserves_elapsed_time_and_interrupts_without_lag() {
        for fps in [30, 60, 144] {
            let mut c = PoseCadence::default();
            let (mut count, mut elapsed) = (0, 0.);
            for i in 0..fps {
                let (step, alpha) = c.tick(1. / fps as f32, 1. / 15., 5, i == 0);
                assert!((0.0..=1.).contains(&alpha));
                if let Some(delta) = step {
                    elapsed += delta;
                    count += 1;
                }
            }
            assert!((14..=16).contains(&count));
            let (step, alpha) = c.tick(0., 0., 5, true);
            assert_eq!(alpha, 1.);
            assert!((elapsed + step.unwrap() - 1.).abs() < 1e-5);
        }
    }

    #[test]
    fn uaf_motion_matching_cubic_hermite_skew_warp_and_ik_on_real_kimodo_bank() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion");
        if !dir.join("bank.json").is_file() {
            return;
        }
        let bank = MotionBank::load_from_dir(&dir).expect("load real Kimodo-SOMA motion bank");
        for (range, name) in bank.clips() {
            if !range.is_empty() {
                assert_eq!(bank.clip_range_of(range.start), *range);
                assert_eq!(bank.clip_range_of(range.end - 1), *range);
                assert!(bank.sample_range_by_prefix(name).is_some());
            }
        }
        assert!(bank.sample_range_by_prefix("missing-style").is_none());
        assert_eq!(bank.bone_names.len(), 21);
        assert!(bank.poses.len() >= 4000);
        assert!(bank.kd_tree.is_some());
        assert_eq!(bank.cumulative_root_xz.len(), bank.poses.len());
        assert_eq!(bank.mirror_table.paired_bone.len(), bank.bone_names.len());
        assert_eq!(bank.upper_body_mask.weights.len(), bank.bone_names.len());

        // Verify Cubic Hermite boundary conditions: W0(0)=1, W1(0)=0, W0(D)=0, W1(D)=0
        let (w0_start, w1_start) = InertializationTrait::hermite_weights(0.0, 0.22);
        let (w0_end, w1_end) = InertializationTrait::hermite_weights(0.22, 0.22);
        assert!((w0_start - 1.0).abs() < 1e-6 && w1_start.abs() < 1e-6);
        assert!(w0_end.abs() < 1e-6 && w1_end.abs() < 1e-6);

        // Verify analytic 2-Bone Leg IK bends knee proportionally when crouching / uneven terrain
        let (dt_crouch, dk_crouch) = FootIkTrait::solve_two_bone_knee_delta(0.42, 0.42, 0.14);
        assert!(dk_crouch > 0.1 && dt_crouch < -0.05);

        let mut warper = MotionWarpingTrait::default();
        warper
            .windows
            .push(WarpWindow::new("VaultApex", 0.0, 0.5, WarpMode::SkewWarp));
        let stack = TraitStack::default_locomotion(warper);
        let mut inst = UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), 0.0, true);
        let target = WarpTarget::new("VaultApex", DVec3::new(0.0, 1.2, 2.0), Quat::IDENTITY);

        let ctx = UafEvalContext {
            dt: 1.0 / 30.0,
            world_pos: DVec3::ZERO,
            world_rot: Quat::IDENTITY,
            mesh_to_world: Quat::IDENTITY,
            trajectory: TrajectoryPrediction::default(),
            warp_targets: &[target],
            physics: PhysicsAnimFeedback {
                grounded: true,
                ground_height_offset: 0.05,
                ..Default::default()
            },
            bank: &bank,
            leg_bone_lengths: [[0.42, 0.42]; 2],
        };
        let rm = stack.tick(&ctx, &mut inst);
        assert!(rm.translation.y > 0.0);
        assert!(rm.translation.z > 0.0);
    }

    #[test]
    fn uaf_walk_and_run_cycles_advance_continuously_with_real_leg_motion() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion");
        if !dir.join("bank.json").is_file() {
            return;
        }
        let bank = MotionBank::load_from_dir(&dir).expect("load real Kimodo-SOMA motion bank");
        let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());

        for style in [
            "run",
            "walk",
            "jog-left",
            "walk-left",
            "strafe-left",
            "strafe-right",
            "backward",
            "slow-walk",
        ] {
            let range = bank
                .sample_range_by_prefix(style)
                .unwrap_or_else(|| panic!("missing {style} range"));

            for &phase in &[0.2f32, 1.9, 3.7, 5.4] {
                let mut inst =
                    UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), phase, false);
                inst.desired_clip_range = Some(range.clone());

                let mut recent_window: Vec<usize> = Vec::with_capacity(240);
                let mut rknee_min = f32::MAX;
                let mut rknee_max = 0.0f32;
                let mut lknee_min = f32::MAX;
                let mut lknee_max = 0.0f32;

                for tick in 0..240 {
                    let ctx = UafEvalContext {
                        dt: 1.0 / 30.0,
                        world_pos: DVec3::ZERO,
                        world_rot: Quat::IDENTITY,
                        mesh_to_world: Quat::IDENTITY,
                        trajectory: TrajectoryPrediction::default(),
                        warp_targets: &[],
                        physics: PhysicsAnimFeedback {
                            grounded: true,
                            ..Default::default()
                        },
                        bank: &bank,
                        leg_bone_lengths: [[0.42, 0.42]; 2],
                    };
                    stack.tick(&ctx, &mut inst);
                    recent_window.push(inst.current_sample);
                    if tick >= 120 {
                        let rk_idx = bank.leg_ik_bones[1].expect("right knee bone");
                        let lk_idx = bank.leg_ik_bones[3].expect("left knee bone");
                        let rk = (2.0
                            * inst.current_pose.rotations[rk_idx]
                                .w
                                .abs()
                                .clamp(0.0, 1.0)
                                .acos())
                        .to_degrees();
                        let lk = (2.0
                            * inst.current_pose.rotations[lk_idx]
                                .w
                                .abs()
                                .clamp(0.0, 1.0)
                                .acos())
                        .to_degrees();
                        rknee_min = rknee_min.min(rk);
                        rknee_max = rknee_max.max(rk);
                        lknee_min = lknee_min.min(lk);
                        lknee_max = lknee_max.max(lk);
                    }
                }
                let tail_unique: std::collections::HashSet<usize> =
                    recent_window[120..].iter().copied().collect();
                assert!(
                    tail_unique.len() >= 45,
                    "{style} (phase={phase}) froze after clip boundary! Only {} distinct frames in ticks 120..240",
                    tail_unique.len()
                );
                assert!(
                    (rknee_max - rknee_min) >= 22.0 && (lknee_max - lknee_min) >= 22.0,
                    "{style} (phase={phase}) knee swing stalled in ticks 120..240: R={:.1}..{:.1}, L={:.1}..{:.1}",
                    rknee_min,
                    rknee_max,
                    lknee_min,
                    lknee_max
                );
            }
        }
    }
}
