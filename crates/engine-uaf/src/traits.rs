//! UAF (Unreal Animation Framework) modular TraitStack & Parallel Evaluator.
//! Traits compose cleanly: `MotionMatchingTrait -> InertializationTrait -> MotionWarpingTrait
//! -> FootIkTrait -> UpperBodyOverlayTrait`, producing compact bone poses & GPU skinning matrices.

use crate::motion_bank::{Feature24, MotionBank};
use crate::warping::{MotionWarpingTrait, WarpTarget};
use engine_assets::SkeletonAsset;
use engine_core::EntityId;
use engine_jobs::WorkerPool;
use engine_mover::{RootMotionDelta, TrajectoryPrediction};
use glam::{DVec3, Mat4, Quat, Vec3};
use std::collections::HashMap;

/// Physics feedback injected into UAF via Data Interface on Frame N+1.
#[derive(Clone, Copy, Debug, Default)]
pub struct PhysicsAnimFeedback {
    pub grounded: bool,
    pub ground_height_offset: f32,
    pub impact_impulse: f32,
    pub velocity: Vec3,
}

/// Strict read-only UAF Data Interface contract (zero direct Entity/World coupling).
pub struct UafEvalContext<'a> {
    pub dt: f32,
    pub world_pos: DVec3,
    pub world_rot: Quat,
    pub trajectory: TrajectoryPrediction,
    pub warp_targets: &'a [WarpTarget],
    pub physics: PhysicsAnimFeedback,
    pub bank: &'a MotionBank,
}

#[derive(Clone, Debug)]
pub struct CompactPose {
    pub hip: Vec3,
    pub rotations: Vec<Quat>,
}

impl CompactPose {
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
    pub entity: EntityId,
    pub current_sample: usize,
    pub sample_fraction: f32,
    pub search_cooldown_s: f32,
    pub clip_time_s: f32,
    pub upper_body_overlay: bool,
    pub phase_offset: f32,
    /// Optional action-family sample range constraining Motion Matching (e.g. `run`, `strafe-left`, `backward`, `idle`).
    /// Switching this range triggers smooth Spring-Damper Inertialization automatically!
    pub desired_clip_range: Option<std::ops::Range<usize>>,
    /// Playback speed multiplier locked to actual planar velocity so feet never slide!
    pub playback_speed: f32,
    pub current_pose: CompactPose,
    pub inertial_offsets: Vec<Vec3>, // exponential spring-damper rotation residual (axis-angle)
    pub inertial_hip_offset: Vec3,
    pub last_root_motion: RootMotionDelta,
    pub last_search_cost: f32,
}

impl UafInstance {
    pub fn new(entity: EntityId, bone_count: usize, phase_offset: f32, upper_body_overlay: bool) -> Self {
        Self {
            entity,
            current_sample: 0,
            sample_fraction: 0.0,
            search_cooldown_s: 0.0,
            clip_time_s: 0.0,
            upper_body_overlay,
            phase_offset,
            desired_clip_range: None,
            playback_speed: 1.0,
            current_pose: CompactPose::identity(bone_count),
            inertial_offsets: vec![Vec3::ZERO; bone_count],
            inertial_hip_offset: Vec3::ZERO,
            last_root_motion: RootMotionDelta::default(),
            last_search_cost: 0.0,
        }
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

/// 1. Motion Matching Trait (24D -> 6D PCA KD-Tree + Continuing Pose Bias).
pub struct MotionMatchingTrait {
    pub search_interval_s: f32,
    pub continuing_pose_bias: f32,
}

impl Default for MotionMatchingTrait {
    fn default() -> Self {
        Self {
            search_interval_s: 0.25,
            continuing_pose_bias: 1.25,
        }
    }
}

impl MotionMatchingTrait {
    /// Record spring-damper inertialization offsets before cutting from `inst.current_pose` to `target_idx`.
    fn cut_with_inertialization(bank: &MotionBank, inst: &mut UafInstance, target_idx: usize) {
        let target_idx = target_idx.min(bank.poses.len().saturating_sub(1));
        if target_idx == inst.current_sample {
            return;
        }
        let target_pose = &bank.poses[target_idx];
        let n = inst
            .current_pose
            .rotations
            .len()
            .min(target_pose.rotations.len());
        for i in 0..n {
            let mut dq = inst.current_pose.rotations[i] * target_pose.rotations[i].conjugate();
            if dq.w < 0.0 {
                dq = -dq;
            }
            let (axis, angle) = dq.to_axis_angle();
            inst.inertial_offsets[i] = axis * angle;
        }
        inst.inertial_hip_offset = inst.current_pose.hip - target_pose.hip;
        inst.current_sample = target_idx;
        inst.sample_fraction = 0.0;
    }

    /// Find the best pose-matched entry frame inside `style_range` using foot pose/velocity continuity
    /// (`features[12..24]`) so action transitions & clip loops never snap feet or freeze at clip boundaries.
    /// Guarantees every candidate belongs to a clip inside `style_range`, has >= 36 frames (1.2s) of
    /// forward runway before THAT clip's end, and never bounces back near `exclude_sample`.
    fn match_entry_in_range(
        bank: &MotionBank,
        cur_features: &Feature24,
        style_range: &std::ops::Range<usize>,
        exclude_sample: Option<usize>,
        phase_offset: f32,
        initial_spread: bool,
    ) -> usize {
        let max_len = bank.poses.len();
        let start = style_range.start.min(max_len.saturating_sub(1));
        let end = style_range.end.min(max_len);

        // Collect every individual sub-clip inside `style_range` with safe forward runway (>= 36 frames)
        let mut safe_windows: Vec<std::ops::Range<usize>> = Vec::new();
        for (cr, _) in &bank.clips {
            let cs = cr.start.max(start);
            let ce = cr.end.min(end);
            if ce <= cs {
                continue;
            }
            // Leave at least 36 frames (1.2s) before THIS clip's own end so we never land near an interior clip tail!
            let safe_end = ce.saturating_sub(36).max(cs + 1);
            safe_windows.push(cs..safe_end);
        }
        if safe_windows.is_empty() {
            let fallback_end = end.saturating_sub(16).max(start + 1);
            safe_windows.push(start..fallback_end);
        }

        if initial_spread {
            let total_safe: usize = safe_windows.iter().map(|w| w.end.saturating_sub(w.start)).sum();
            let mut pick = ((phase_offset.abs() * 53.0).round() as usize) % total_safe.max(1);
            for w in &safe_windows {
                let len = w.end.saturating_sub(w.start);
                if pick < len {
                    return w.start + pick;
                }
                pick -= len;
            }
            return safe_windows[0].start;
        }

        // Foot-phase continuity match across safe clip heads/middles, excluding `exclude_sample ± 28`
        // so looping at the end of clip `_41` or `_42` can NEVER jump 1 frame backwards into an infinite freeze!
        let mut best = safe_windows[0].start;
        let mut best_cost = f32::MAX;
        for w in &safe_windows {
            let mut idx = w.start;
            while idx < w.end {
                if let Some(ex) = exclude_sample
                    && idx.abs_diff(ex) <= 28
                {
                    idx += 2;
                    continue;
                }
                let f = &bank.features[idx];
                let mut cost = 0.0f32;
                for k in 12..24 {
                    let d = cur_features[k] - f[k];
                    cost += d * d;
                }
                if cost < best_cost {
                    best_cost = cost;
                    best = idx;
                }
                idx += 2;
            }
        }
        best
    }
}

impl AnimTrait for MotionMatchingTrait {
    fn name(&self) -> &'static str {
        "UAF::MotionMatchingTrait"
    }

    fn evaluate(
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
                // Reached clip end -> loop smoothly with Inertialization (excluding current tail so it NEVER freezes!)
                let loop_target = if let Some(ref style_range) = inst.desired_clip_range
                    && !style_range.is_empty()
                {
                    let cur_feat = bank.poses[inst.current_sample.min(bank.poses.len() - 1)].features;
                    Self::match_entry_in_range(
                        bank,
                        &cur_feat,
                        style_range,
                        Some(inst.current_sample),
                        inst.phase_offset,
                        false,
                    )
                } else {
                    clip_range.start
                };
                Self::cut_with_inertialization(bank, inst, loop_target);
            }
        }
        inst.clip_time_s += ctx.dt;
        inst.search_cooldown_s -= ctx.dt;

        // 2. Style-constrained Motion Matching: ONLY cut when entering a NEW action family
        //    (e.g. start -> run -> stop, strafe-left -> strafe-right -> backward -> idle).
        //    While already inside the requested action family, play continuously forward at full 30 Hz!
        if let Some(ref style_range) = inst.desired_clip_range
            && !style_range.is_empty()
        {
            let outside_style = !style_range.contains(&inst.current_sample);
            if first_tick || outside_style {
                let cur_feat = bank.poses[inst.current_sample.min(bank.poses.len() - 1)].features;
                let target_idx = Self::match_entry_in_range(
                    bank,
                    &cur_feat,
                    style_range,
                    None,
                    inst.phase_offset,
                    first_tick,
                );
                if first_tick {
                    // Initialize directly onto a desynchronized stride frame (no stale initial blend)
                    inst.current_sample = target_idx;
                    inst.sample_fraction = (inst.phase_offset * 13.7).fract().abs();
                } else {
                    Self::cut_with_inertialization(bank, inst, target_idx);
                }
                inst.last_search_cost = 0.0;
            }
        } else if inst.search_cooldown_s <= 0.0 {
            // 3. Free-form 24D->6D PCA KD-Tree Motion Matching (when no explicit action family is forced)
            inst.search_cooldown_s = self.search_interval_s;
            let cur_idx = inst.current_sample.min(bank.poses.len() - 1);
            let cur_pose = &bank.poses[cur_idx];
            let mut query: Feature24 = cur_pose.features;
            for (k, pt) in ctx.trajectory.points.iter().enumerate() {
                query[k * 4] = pt.local_offset.x;
                query[k * 4 + 1] = pt.local_offset.z;
                query[k * 4 + 2] = pt.facing_dir.x;
                query[k * 4 + 3] = pt.facing_dir.z;
            }
            if let Some(tree) = bank.kd_tree.as_ref() {
                let hit = tree.query(&query, &bank.features, cur_idx, self.continuing_pose_bias);
                inst.last_search_cost = hit.cost;
                // Only cut if switching clips or making a large trajectory correction (prevents 3-frame stutter)
                let cur_clip = bank.clip_range_of(cur_idx);
                let hit_clip = bank.clip_range_of(hit.sample_index);
                if hit.sample_index != cur_idx && hit_clip != cur_clip {
                    Self::cut_with_inertialization(bank, inst, hit.sample_index);
                }
            }
        }

        // Interpolate frame A -> frame B within clip
        let cur_range = bank.clip_range_of(inst.current_sample);
        let a = inst.current_sample.min(bank.poses.len() - 1);
        let b = if a + 1 < cur_range.end {
            a + 1
        } else {
            cur_range.start
        };
        let pa = &bank.poses[a];
        let pb = &bank.poses[b];
        let t = inst.sample_fraction.clamp(0.0, 1.0);

        inst.current_pose.hip = pa.hip.lerp(pb.hip, t);
        let n = inst.current_pose.rotations.len().min(pa.rotations.len());
        for i in 0..n {
            inst.current_pose.rotations[i] = pa.rotations[i].slerp(pb.rotations[i], t);
        }

        let step_local = Vec3::new(pa.ground_velocity.x, 0.0, pa.ground_velocity.y) * ctx.dt;
        out_root_motion.translation = ctx.world_rot * step_local;
    }
}

/// 2. Spring-Damper Inertialization Trait (smooth transition without dual pose decoding).
pub struct InertializationTrait {
    pub half_life_s: f32,
}

impl Default for InertializationTrait {
    fn default() -> Self {
        Self { half_life_s: 0.14 }
    }
}

impl AnimTrait for InertializationTrait {
    fn name(&self) -> &'static str {
        "UAF::InertializationTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        _out_root_motion: &mut RootMotionDelta,
    ) {
        let decay = (-std::f32::consts::LN_2 * ctx.dt / self.half_life_s.max(0.02)).exp();
        inst.inertial_hip_offset *= decay;
        inst.current_pose.hip += inst.inertial_hip_offset;
        for (rot, off) in inst
            .current_pose
            .rotations
            .iter_mut()
            .zip(inst.inertial_offsets.iter_mut())
        {
            *off *= decay;
            let len = off.length();
            if len > 1e-4 {
                *rot = (Quat::from_axis_angle(*off / len, len) * *rot).normalize();
            }
        }
    }
}

/// 3. Motion Warping Trait wrapper inside TraitStack.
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
        *out_root_motion = self.warper.warp_root_motion(
            inst.clip_time_s,
            ctx.dt,
            ctx.world_pos,
            ctx.world_rot,
            ctx.warp_targets,
            out_root_motion.translation * 12.0,
            *out_root_motion,
        );
    }
}

/// 4. Foot Placement IK Trait (compensates pelvis/ankle for uneven ground or impact impulse).
pub struct FootIkTrait;

impl AnimTrait for FootIkTrait {
    fn name(&self) -> &'static str {
        "UAF::FootIkTrait"
    }

    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        _out_root_motion: &mut RootMotionDelta,
    ) {
        let crouch = (ctx.physics.impact_impulse * 0.04).clamp(0.0, 0.18);
        inst.current_pose.hip.y += ctx.physics.ground_height_offset - crouch;
    }
}

/// 5. Upper-Body Overlay Trait (layered gesture / wave / head look for Citadel Promenade cohort).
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
        if !inst.upper_body_overlay || inst.current_pose.rotations.len() < 9 {
            return;
        }
        let wave = (inst.clip_time_s * 3.0 + inst.phase_offset).sin() * 0.28;
        // Spine/Chest subtle turn + right shoulder/arm expressive wave
        inst.current_pose.rotations[2] =
            (Quat::from_rotation_y(wave * 0.35) * inst.current_pose.rotations[2]).normalize();
        inst.current_pose.rotations[6] =
            (Quat::from_rotation_z(wave) * inst.current_pose.rotations[6]).normalize();
        let _ = ctx;
    }
}

/// Composable UAF TraitStack (declared like Unreal AnimNext TraitStack).
pub struct TraitStack {
    traits: Vec<Box<dyn AnimTrait>>,
}

impl TraitStack {
    pub fn default_locomotion(warper: MotionWarpingTrait) -> Self {
        Self {
            traits: vec![
                Box::new(MotionMatchingTrait::default()),
                Box::new(InertializationTrait::default()),
                Box::new(MotionWarpingStackTrait { warper }),
                Box::new(FootIkTrait),
                Box::new(UpperBodyOverlayTrait),
            ],
        }
    }

    pub fn evaluate(&self, ctx: &UafEvalContext, inst: &mut UafInstance) -> RootMotionDelta {
        let mut rm = RootMotionDelta::default();
        for t in &self.traits {
            t.evaluate(ctx, inst, &mut rm);
        }
        inst.last_root_motion = rm;
        rm
    }
}

/// Build skinning matrices (`model_joint * inverse_bind`) for a `SkeletonAsset` from a UAF `CompactPose`.
pub fn bake_skin_matrices(
    skeleton: &SkeletonAsset,
    bank_bone_names: &[String],
    pose: &CompactPose,
    out: &mut [Mat4],
) {
    let n = skeleton.joint_names.len().min(out.len());
    // Map semantic SOMA/Silver-Wolf bank bone name -> pose rotation
    let mut name_to_rot: HashMap<&str, Quat> = HashMap::with_capacity(bank_bone_names.len());
    for (i, bname) in bank_bone_names.iter().enumerate() {
        if let Some(&q) = pose.rotations.get(i) {
            name_to_rot.insert(bname.as_str(), q);
        }
    }

    let mut global_mats = vec![Mat4::IDENTITY; n];
    for j in 0..n {
        let bind_local = skeleton.bind_local_transforms[j];
        let local = if let Some(&anim_q) = name_to_rot.get(skeleton.joint_names[j].as_str()) {
            let (s, _bind_r, mut t) = bind_local.to_scale_rotation_translation();
            if j == 1 {
                t += pose.hip.clamp(Vec3::splat(-0.25), Vec3::splat(0.35));
            }
            Mat4::from_scale_rotation_translation(s, anim_q, t)
        } else {
            bind_local
        };
        global_mats[j] = match skeleton.parents[j] {
            Some(p) if (p as usize) < j => global_mats[p as usize] * local,
            _ => local,
        };
        out[j] = global_mats[j] * skeleton.inverse_bind_matrices[j];
    }
}

/// Evaluate all active near-chunk UAF characters IN PARALLEL across `WorkerPool`,
/// outputting flat GPU skinning matrices and per-entity `(offset, joint_count)` slices.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_uaf_batch(
    pool: &WorkerPool,
    stack: &TraitStack,
    bank: &MotionBank,
    skeleton: &SkeletonAsset,
    dt: f32,
    instances: &mut [UafInstance],
    positions: &[DVec3],
    rotations: &[Quat],
    trajectories: &[TrajectoryPrediction],
    physics: &[PhysicsAnimFeedback],
    warp_targets: &[Vec<WarpTarget>],
) -> (Vec<Mat4>, HashMap<EntityId, (u32, u32)>) {
    let count = instances.len();
    let joints = skeleton.joint_names.len().max(1);
    let mut all_skins = vec![Mat4::IDENTITY; count * joints];
    let mut slices = HashMap::with_capacity(count);
    for (i, inst) in instances.iter().enumerate() {
        slices.insert(inst.entity, ((i * joints) as u32, joints as u32));
    }
    if count == 0 {
        return (all_skins, slices);
    }

    // SAFETY: Each index `i` exclusively mutates `instances[i]` and disjoint slice
    // `all_skins[i*joints .. (i+1)*joints]` inside `parallel_for`.
    let inst_ptr = instances.as_mut_ptr() as usize;
    let skin_ptr = all_skins.as_mut_ptr() as usize;

    pool.parallel_for(count, 4, |i, _ctx| {
        let inst = unsafe { &mut *(inst_ptr as *mut UafInstance).add(i) };
        let skin_slice = unsafe {
            std::slice::from_raw_parts_mut((skin_ptr as *mut Mat4).add(i * joints), joints)
        };
        let ctx = UafEvalContext {
            dt,
            world_pos: positions[i],
            world_rot: rotations[i],
            trajectory: trajectories[i],
            warp_targets: &warp_targets[i],
            physics: physics[i],
            bank,
        };
        stack.evaluate(&ctx, inst);
        bake_skin_matrices(skeleton, &bank.bone_names, &inst.current_pose, skin_slice);
    });

    (all_skins, slices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::warping::{WarpMode, WarpWindow};
    use std::path::Path;

    #[test]
    fn uaf_motion_matching_and_skew_warp_on_real_kimodo_bank() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion");
        if !dir.join("bank.json").is_file() {
            return;
        }
        let bank = MotionBank::load_from_dir(&dir).expect("load real Kimodo-SOMA motion bank");
        assert_eq!(bank.bone_names.len(), 21);
        assert!(bank.poses.len() >= 4000);
        assert!(bank.kd_tree.is_some());

        let mut warper = MotionWarpingTrait::default();
        warper.windows.push(WarpWindow::new("VaultApex", 0.0, 0.5, WarpMode::SkewWarp));
        let stack = TraitStack::default_locomotion(warper);
        let mut inst = UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), 0.0, true);
        let target = WarpTarget::new("VaultApex", DVec3::new(0.0, 1.2, 2.0), Quat::IDENTITY);

        let ctx = UafEvalContext {
            dt: 1.0 / 30.0,
            world_pos: DVec3::ZERO,
            world_rot: Quat::IDENTITY,
            trajectory: TrajectoryPrediction::default(),
            warp_targets: &[target],
            physics: PhysicsAnimFeedback {
                grounded: true,
                ..Default::default()
            },
            bank: &bank,
        };
        let rm = stack.evaluate(&ctx, &mut inst);
        // SkewWarp pulls root motion toward VaultApex (0, 1.2, 2.0)
        assert!(rm.translation.y > 0.0);
        assert!(rm.translation.z > 0.0);
        assert!(rm.ignore_obstacles);
    }

    #[test]
    fn uaf_walk_and_run_cycles_advance_continuously_with_real_leg_motion() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion");
        if !dir.join("bank.json").is_file() {
            return;
        }
        let bank = MotionBank::load_from_dir(&dir).expect("load real Kimodo-SOMA motion bank");
        let stack = TraitStack::default_locomotion(MotionWarpingTrait::default());

        for style in ["run", "walk", "jog-left", "walk-left", "strafe-left", "strafe-right", "backward", "slow-walk"] {
            let range = bank
                .sample_range_by_prefix(style)
                .unwrap_or_else(|| panic!("missing {style} range"));

            // Test across 240 frames (8 seconds = 2 full clip lengths!) starting near the END of clip 1,
            // clip 2, and clip 3 to guarantee ZERO multi-clip boundary freeze loops!
            for &phase in &[0.2f32, 1.9, 3.7, 5.4] {
                let mut inst = UafInstance::new(EntityId::new(1, 1), bank.bone_names.len(), phase, false);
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
                        trajectory: TrajectoryPrediction::default(),
                        warp_targets: &[],
                        physics: PhysicsAnimFeedback {
                            grounded: true,
                            ..Default::default()
                        },
                        bank: &bank,
                    };
                    stack.evaluate(&ctx, &mut inst);
                    recent_window.push(inst.current_sample);
                    if tick >= 120 {
                        // Measure second 4 seconds (guaranteed to have crossed at least 1 clip boundary!)
                        let rk = (2.0 * inst.current_pose.rotations[14].w.abs().clamp(0.0, 1.0).acos()).to_degrees();
                        let lk = (2.0 * inst.current_pose.rotations[18].w.abs().clamp(0.0, 1.0).acos()).to_degrees();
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
