//! Motion matching, sampling and velocity-continuous transitions.
use super::{CompactPose, MotionBank, UafEvalContext, UafInstance};
use engine_core::motion::RootMotionDelta;
use glam::{Quat, Vec3};
use std::ops::Range;

/// Per-update diagnostics. A missing optional index and an exhausted filter
/// are distinct from skipping a search and from accepting the current sample.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub enum SearchOutcome {
    #[default]
    Skipped,
    NoIndex,
    NoMatch,
    Candidate(crate::SearchHit),
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionReason {
    #[default]
    Inactive,
    InitialStyle,
    Continue,
    Loop,
    Background,
    StyleChange,
    DatabaseChange,
    ClipEnd,
    HoldLast,
    BetterCandidate,
}
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct MotionDecision {
    pub revision: u64,
    pub from: usize,
    pub current: usize,
    pub reason: SelectionReason,
    pub search: SearchOutcome,
    /// Database of the playing sample, retained between searches.
    pub database: Option<crate::DatabaseId>,
}

/// Piecewise-linear `(time_since_last_jump_s, continuing_pose_bias)` curve mirroring UE6
/// PoseSearch continuing-pose cost bias scheduling: strongly favors keeping the current clip
/// immediately after a cut to suppress thrashing, then relaxes smoothly over time.
#[derive(Clone, Debug, PartialEq)]
pub struct ContinuingPoseBiasCurve {
    keys: Vec<(f32, f32)>,
}

impl ContinuingPoseBiasCurve {
    /// Construct from `(time_s, bias)` control points (automatically sorted by `time_s`).
    pub fn new(mut keys: Vec<(f32, f32)>) -> Self {
        keys.retain(|(t, b)| t.is_finite() && b.is_finite() && *t >= 0.0);
        keys.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { keys }
    }

    pub fn constant(bias: f32) -> Self {
        Self::new(vec![(0.0, bias)])
    }

    /// Convenience two-point decay from `initial_bias` at `t = 0` down to `steady_bias` at `decay_s`.
    pub fn linear_decay(initial_bias: f32, steady_bias: f32, decay_s: f32) -> Self {
        Self::new(vec![(0.0, initial_bias), (decay_s.max(0.01), steady_bias)])
    }

    pub fn evaluate(&self, time_since_last_jump_s: f32) -> f32 {
        let Some(&(t0, b0)) = self.keys.first() else {
            return 0.0;
        };
        let t = time_since_last_jump_s.max(0.0);
        if t <= t0 || self.keys.len() == 1 {
            return b0;
        }
        for win in self.keys.windows(2) {
            let (ta, ba) = win[0];
            let (tb, bb) = win[1];
            if t <= tb {
                let span = (tb - ta).max(1e-6);
                let alpha = ((t - ta) / span).clamp(0.0, 1.0);
                return ba + (bb - ba) * alpha;
            }
        }
        self.keys.last().map_or(0.0, |&(_, b)| b)
    }
}

/// Search policy for locomotion. On a hidden branch only the clip clock advances.
pub struct MotionMatchingTrait {
    pub search_interval_s: f32,
    pub continuing_pose_bias: f32,
    /// Optional time-varying continuing-pose cost bias curve overriding `continuing_pose_bias`.
    pub continuing_pose_bias_curve: Option<ContinuingPoseBiasCurve>,
    pub pose_jump_threshold_time_s: f32,
}

impl Default for MotionMatchingTrait {
    fn default() -> Self {
        Self {
            search_interval_s: 0.20,
            continuing_pose_bias: 1.25,
            continuing_pose_bias_curve: None,
            pose_jump_threshold_time_s: 0.18,
        }
    }
}

impl MotionMatchingTrait {
    /// Evaluate the active continuing-pose cost bias for the actor's `time_since_last_jump_s`.
    #[inline]
    pub fn effective_continuing_bias(&self, time_since_last_jump_s: f32) -> f32 {
        self.continuing_pose_bias_curve
            .as_ref()
            .map_or(self.continuing_pose_bias, |c| {
                c.evaluate(time_since_last_jump_s)
            })
    }
    /// Pick from the usable part of each clip without allocating a temporary
    /// array per actor. Keep the authored phase distribution across clips.
    fn spread_initial_sample(bank: &MotionBank, style: &Range<usize>, phase: f32) -> usize {
        let start = style.start.min(bank.poses.len().saturating_sub(1));
        let end = style.end.min(bank.poses.len());
        let windows = bank.clips().iter().filter_map(|(clip, _)| {
            let lo = clip.start.max(start);
            let hi = clip.end.min(end);
            (hi > lo).then(|| {
                if bank.is_looped(lo) {
                    lo..hi
                } else {
                    lo..hi.saturating_sub(36).max(lo + 1)
                }
            })
        });
        let seed = (phase.abs() * 53.).round() as usize;
        let total = windows.clone().map(|window| window.len()).sum::<usize>();
        if total == 0 {
            return start + seed % end.saturating_sub(16).saturating_sub(start).max(1);
        }
        let mut pick = seed % total;
        for window in windows {
            if pick < window.len() {
                return window.start + pick;
            }
            pick -= window.len();
        }
        unreachable!("phase lies in one of the nonempty windows")
    }

    /// Both free and style-constrained searches use the displayed foot history.
    fn search(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        style: Option<&Range<usize>>,
        exclude_near: Option<usize>,
    ) -> usize {
        let bank = ctx.bank;
        let current = inst.current_sample;
        let bias = if style.is_some() {
            0.
        } else {
            self.effective_continuing_bias(inst.time_since_last_jump_s)
        };
        if let Some(tree) = &bank.kd_tree {
            let mut query = bank.poses[current].features;
            if let Some(feet) = inst.history.foot_features(inst.mirrored) {
                query[12..].copy_from_slice(&feet);
            }
            for (k, pt) in ctx.trajectory.points.iter().enumerate() {
                query[k * 4] = pt.local_offset.x;
                query[k * 4 + 1] = pt.local_offset.z;
                query[k * 4 + 2] = pt.facing_dir.x;
                query[k * 4 + 3] = pt.facing_dir.z;
            }
            let hit = tree.query_filtered(
                &query,
                &bank.features,
                &crate::KdQueryFilter {
                    current_sample: current,
                    continuing_bias: bias,
                    allowed_range: style,
                    valid_runway: &bank.valid_runway,
                    reselect_history: &inst.reselect_history,
                    exclude_near,
                },
            );
            inst.decision.search = hit.map_or(SearchOutcome::NoMatch, SearchOutcome::Candidate);
            return hit.map_or(current, |h| h.sample_index);
        }
        inst.decision.search = SearchOutcome::NoIndex;
        if exclude_near.is_some() {
            return current;
        }
        style.map_or(current, |range| {
            Self::spread_initial_sample(bank, range, inst.phase_offset)
        })
    }

    fn match_databases(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        inertialization: &InertializationTrait,
        style: Option<&Range<usize>>,
        initial: bool,
        end: bool,
    ) {
        let bank = ctx.bank;
        let mode = inst.interrupt_mode;
        let event_tag = inst.pending_event_tag.take();
        let changed = std::mem::take(&mut inst.databases_changed);
        let active = bank.database_is_current(inst);
        let redirect = style.is_some_and(|r| !r.contains(&inst.current_sample));
        let force_interrupt = mode.forces_search();
        let db_interrupt = changed && mode.interrupts_on_database_change();
        let due = inst.search_cooldown_s <= 0.
            && (end || inst.time_since_last_jump_s >= self.pose_jump_threshold_time_s);
        if !(initial
            || force_interrupt
            || db_interrupt
            || event_tag.is_some()
            || due
            || (active && redirect))
        {
            return;
        }
        // Reset one-shot ForceInterrupt back to InterruptOnDatabaseChange after firing.
        if force_interrupt {
            inst.interrupt_mode = crate::PoseSearchInterruptMode::InterruptOnDatabaseChange;
        }
        inst.search_cooldown_s = self.search_interval_s.max(inst.cadence.interval * 4.);
        let before_query = inst.current_sample;
        if initial && let Some(range) = style {
            inst.current_sample = Self::spread_initial_sample(bank, range, inst.phase_offset);
        }
        let invalidate_continuing = event_tag.is_some()
            || (mode.invalidates_continuing_pose() && (force_interrupt || changed));
        let query = crate::PoseQuery {
            actor: inst,
            trajectory: &ctx.trajectory,
            allowed_range: style,
            continuing_bias: if initial
                || changed
                || !active
                || redirect
                || end
                || invalidate_continuing
            {
                0.
            } else {
                self.effective_continuing_bias(inst.time_since_last_jump_s)
            },
            exclude_near: (end && !initial && !redirect && !changed && event_tag.is_none())
                .then_some(inst.current_sample),
            event_tag: event_tag.as_deref(),
            invalidate_continuing_pose: invalidate_continuing,
        };
        let Some(hit) = bank.match_pose(&query) else {
            inst.current_sample = before_query;
            inst.decision.search = SearchOutcome::NoMatch;
            if !active || redirect {
                inst.decision.database = None;
            }
            return;
        };
        inst.decision.search = SearchOutcome::Candidate(hit);
        inst.decision.database = hit.database;
        let target = hit.sample_index;
        if initial {
            inst.current_sample = target;
            inst.sample_fraction = 0.;
            inst.decision.reason = SelectionReason::InitialStyle;
        } else if target != inst.current_sample {
            let close = bank.clip_range_of(inst.current_sample).contains(&target)
                && (inst.current_sample.abs_diff(target) as f32)
                    < self.pose_jump_threshold_time_s * bank.fps;
            if !close || end || redirect || invalidate_continuing {
                inertialization.cut(bank, inst, target);
                inst.decision.reason = if changed {
                    SelectionReason::DatabaseChange
                } else if redirect {
                    SelectionReason::StyleChange
                } else if end {
                    SelectionReason::ClipEnd
                } else {
                    SelectionReason::BetterCandidate
                };
            }
        }
        // Apply UE6 `WantedPlayRate` speed scaling when configured.
        if let Some((min_rate, max_rate)) = inst.wanted_play_rate {
            let pose_speed = bank.poses[inst.current_sample].ground_velocity.length();
            let desired = ctx.trajectory.desired_speed;
            if pose_speed > 0.05 && desired > 0.05 && min_rate <= max_rate {
                inst.playback_speed = (desired / pose_speed).clamp(min_rate, max_rate);
            }
        }
    }

    pub(crate) fn advance(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        inertialization: &InertializationTrait,
        playing: bool,
    ) -> RootMotionDelta {
        let bank = ctx.bank;
        inst.decision = MotionDecision {
            revision: inst.last_update.revision,
            database: inst.decision.database,
            from: inst.current_sample,
            current: inst.current_sample,
            ..Default::default()
        };
        if bank.poses.is_empty() {
            return RootMotionDelta::default();
        }
        let first_tick = !inst.initialized;
        let clip = bank.clip_range_of(inst.current_sample);
        let frames = inst.playback_frames(ctx);
        let style = inst
            .desired_clip_range
            .clone()
            .filter(|r| !r.is_empty() && r.end <= bank.poses.len());
        let previous_fraction = inst.sample_fraction;
        let advance = previous_fraction + frames;
        let next = inst.current_sample.saturating_add(advance.floor() as usize);
        let end = !bank.is_looped(inst.current_sample) && next >= clip.end - 1;
        if end {
            inst.current_sample = clip.end - 1;
            inst.sample_fraction = 0.;
            inst.decision.reason = SelectionReason::HoldLast;
        } else {
            inst.current_sample = clip.start + (next - clip.start) % clip.len();
            inst.sample_fraction = advance.fract();
            inst.decision.reason = if next >= clip.end {
                SelectionReason::Loop
            } else {
                SelectionReason::Continue
            };
        }
        if inst.decision.reason == SelectionReason::Loop {
            inst.clip_time_s = ((inst.current_sample - clip.start) as f32 + inst.sample_fraction)
                / bank.fps.max(1.0);
        } else {
            inst.clip_time_s += ctx.dt;
        }
        inst.search_cooldown_s -= ctx.dt;
        inst.time_since_last_jump_s += ctx.dt;
        if !playing {
            inst.decision.current = inst.current_sample;
            inst.decision.reason = SelectionReason::Background;
            return RootMotionDelta::default();
        }
        inst.initialized = true;

        if bank.pose_search_dimensions().is_some() {
            self.match_databases(ctx, inst, inertialization, style.as_ref(), first_tick, end);
        } else if let Some(range) = style {
            if first_tick {
                inst.current_sample = Self::spread_initial_sample(bank, &range, inst.phase_offset);
                inst.sample_fraction = if !bank.is_looped(inst.current_sample)
                    && inst.current_sample + 1 == bank.clip_range_of(inst.current_sample).end
                {
                    0.
                } else {
                    (inst.phase_offset * 13.7).fract().abs()
                };
                inst.decision.reason = SelectionReason::InitialStyle;
            } else if !range.contains(&inst.current_sample)
                && inst.time_since_last_jump_s >= self.pose_jump_threshold_time_s * 0.5
            {
                let target = self.search(ctx, inst, Some(&range), None);
                if target != inst.current_sample {
                    inertialization.cut(bank, inst, target);
                    inst.decision.reason = SelectionReason::StyleChange;
                }
            } else if end && inst.search_cooldown_s <= 0. && range.contains(&inst.current_sample) {
                let target = self.search(ctx, inst, Some(&range), Some(inst.current_sample));
                if target != inst.current_sample {
                    inertialization.cut(bank, inst, target);
                    inst.decision.reason = SelectionReason::ClipEnd;
                } else {
                    inst.search_cooldown_s = self.search_interval_s.max(inst.cadence.interval * 4.);
                }
            }
        } else if inst.search_cooldown_s <= 0.
            && inst.time_since_last_jump_s >= self.pose_jump_threshold_time_s
        {
            inst.search_cooldown_s = self.search_interval_s.max(inst.cadence.interval * 4.);
            let target = self.search(ctx, inst, None, None);
            if !bank.clip_range_of(inst.current_sample).contains(&target) {
                inertialization.cut(bank, inst, target);
                inst.decision.reason = SelectionReason::BetterCandidate;
            }
        }

        inst.decision.current = inst.current_sample;
        let root_dt = if inst.decision.reason == SelectionReason::HoldLast && frames > 0. {
            let remaining = (clip.end - 1 - inst.decision.from) as f32 - previous_fraction;
            ctx.dt * (remaining / frames).clamp(0., 1.)
        } else {
            ctx.dt
        };
        let velocity = bank.poses[inst.current_sample].ground_velocity;
        let x = if inst.mirrored {
            -velocity.x
        } else {
            velocity.x
        };
        RootMotionDelta {
            translation: ctx.world_rot * (Vec3::new(x, 0., velocity.y) * root_dt),
            yaw_delta: 0.,
        }
    }
}

impl UafInstance {
    pub(crate) fn playback_frames(&self, ctx: &UafEvalContext) -> f32 {
        ctx.dt.max(0.) * ctx.bank.fps * self.playback_speed.clamp(0.45, 1.85)
    }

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
        } else if bank.is_looped(a) {
            range.start
        } else {
            a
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
    let ra = bank.pose_rotations(a);
    let rb = bank.pose_rotations(b);
    // Swap left/right sources during sampling. Reflection across the YZ
    // plane negates hip X and the Y/Z components of each quaternion.
    pose.hip = crate::MirrorBoneTable::mirror_hip(pa.hip.lerp(pb.hip, t), mirrored);
    for (i, dst) in pose.rotations.iter_mut().enumerate() {
        let src = bank.mirror_table.source_bone(i, mirrored);
        let (Some(a), Some(b)) = (ra.get(src), rb.get(src)) else {
            continue;
        };
        *dst = crate::MirrorBoneTable::mirror_rotation(a.slerp(*b, t), mirrored);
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

/// Capture velocity residuals on a cut, advance time in Update and apply once in Evaluate.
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

    fn cut(&self, bank: &MotionBank, inst: &mut UafInstance, target_idx: usize) {
        let target_idx = target_idx.min(bank.poses.len().saturating_sub(1));
        if target_idx == inst.current_sample {
            return;
        }
        let clip = bank.clip_range_of(target_idx);
        let next_idx = if target_idx + 1 < clip.end {
            target_idx + 1
        } else if bank.is_looped(target_idx) {
            clip.start
        } else {
            clip.end - 1
        };
        let target_pose = &bank.poses[target_idx];
        let target_next = &bank.poses[next_idx];
        let target_rots = bank.pose_rotations(target_idx);
        let target_next_rots = bank.pose_rotations(next_idx);
        let inv_dt = 1.0 / inst.prev_dt.max(1.0 / 120.0);
        let effective_fps = bank.fps.max(1.0) * inst.playback_speed.clamp(0.45, 1.85);
        let d = self.default_duration_s.clamp(0.08, 0.45);
        let mirrored = inst.mirrored;
        let n = inst.current_pose.rotations.len().min(target_rots.len());
        if inst.hermite_rot_x0.len() < n {
            inst.hermite_rot_x0.resize(n, Vec3::ZERO);
            inst.hermite_rot_v0.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let dst_q = bank.mirror_table.sample_rotation(target_rots, i, mirrored);
            let dst_next_q = bank
                .mirror_table
                .sample_rotation(target_next_rots, i, mirrored);
            let cur_q = inst.current_pose.rotations[i];
            let prev_q = inst.prev_pose.rotations.get(i).copied().unwrap_or(cur_q);
            let x0 = quat_delta_axis_angle(cur_q, dst_q);
            let src_vel = quat_delta_axis_angle(cur_q, prev_q) * inv_dt;
            let dst_vel = quat_delta_axis_angle(dst_next_q, dst_q) * effective_fps;
            // Limit overshoot when crossing between clips with different speeds.
            let rel_v = (src_vel - dst_vel).clamp_length_max((x0.length() * 2.5 / d).max(1.5));
            inst.hermite_rot_x0[i] = x0;
            inst.hermite_rot_v0[i] = rel_v;
        }
        let target_hip = crate::MirrorBoneTable::mirror_hip(target_pose.hip, mirrored);
        let target_next_hip = crate::MirrorBoneTable::mirror_hip(target_next.hip, mirrored);
        let hip_x0 = inst.current_pose.hip - target_hip;
        let hip_src_v = (inst.current_pose.hip - inst.prev_pose.hip) * inv_dt;
        let hip_dst_v = (target_next_hip - target_hip) * effective_fps;
        inst.hermite_hip_x0 = hip_x0;
        inst.hermite_hip_v0 =
            (hip_src_v - hip_dst_v).clamp_length_max((hip_x0.length() * 2.5 / d).max(0.8));
        inst.hermite_elapsed_s = 0.0;
        inst.hermite_duration_s = d;

        inst.current_sample = target_idx;
        inst.sample_fraction = 0.0;
        inst.clip_time_s = (target_idx - clip.start) as f32 / bank.fps.max(1.0);
        inst.record_reselect(target_idx);
    }

    pub(crate) fn advance(&self, dt: f32, inst: &mut UafInstance) -> bool {
        inst.hermite_elapsed_s += dt;
        inst.hermite_elapsed_s < inst.hermite_duration_s
    }

    pub(crate) fn apply(&self, inst: &mut UafInstance) {
        let (w0, w1) = Self::hermite_weights(inst.hermite_elapsed_s, inst.hermite_duration_s);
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
