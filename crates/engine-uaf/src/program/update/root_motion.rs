//! Locomotion root-motion resolution, interaction alignment, footsteps, and foot-lock updates.

use super::super::*;

impl EvaluationGraph {
    pub(super) fn resolve_root_motion(
        &self,
        stack: &TraitStack,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        signals: Signals,
        playing: bool,
    ) -> RootMotionDelta {
        let mut root = if !self.matching.is_empty() {
            stack
                .matching
                .advance(ctx, inst, &stack.inertialization, playing)
        } else {
            inst.decision = crate::MotionDecision {
                revision: inst.last_update.revision,
                ..Default::default()
            };
            RootMotionDelta::default()
        };
        // Fixed-step Mover has already warped and resolved traversal motion.
        if ctx.physics.traversal.is_some()
            || ctx.physics.traversal_root.translation != glam::Vec3::ZERO
            || ctx.physics.traversal_root.yaw_delta != 0.
        {
            root = ctx.physics.traversal_root;
            if let Some(extra) = ctx.physics.motion_root {
                root.translation += extra.translation;
                root.yaw_delta += extra.yaw_delta;
            }
        } else if ctx.physics.motion_root.is_some() || signals.motion.is_some() {
            root = ctx.physics.motion_root.unwrap_or_default();
        } else if playing {
            root = stack.warping.warp_root_motion(ctx, inst, root);
        }
        // Apply active UE6 `UAFWarping` `SteeringTrait` look-ahead angular steering.
        if !self.steering_nodes.is_empty() {
            for (nid, node) in self.nodes.iter().enumerate() {
                if let Op::Steering(_, steer_idx) = node.op
                    && inst.last_update.active.contains(nid)
                {
                    root = crate::SteeringTrait::steer_root_motion(
                        &self.steering_nodes[steer_idx],
                        ctx,
                        root,
                    );
                }
            }
        }
        root
    }

    pub(super) fn apply_interaction_align(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        root: &mut RootMotionDelta,
    ) {
        if self.align_nodes.is_empty() || !inst.interaction_align.as_ref().is_some_and(|t| t.active)
        {
            return;
        }
        let Some(align_idx) = self
            .nodes
            .iter()
            .enumerate()
            .find_map(|(nid, node)| match node.op {
                Op::InteractionAlign(_, idx) if inst.last_update.active.contains(nid) => Some(idx),
                _ => None,
            })
        else {
            return;
        };
        let Some(target) = inst.interaction_align.as_mut() else {
            return;
        };
        let cfg = &self.align_nodes[align_idx];
        let dt = ctx.dt.max(0.0);
        if dt <= 0.0 {
            return;
        }
        let rem = target.time_remaining_s.max(dt);
        let progress = if cfg.blend_duration_s > 0.0 {
            1.0 - (rem / cfg.blend_duration_s).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let alpha = (dt / rem).clamp(0.0, 1.0) * (0.25 + 0.75 * cfg.curve.sample(progress));
        if cfg.warp_translation {
            let delta = (target.target_pos - ctx.world_pos).as_vec3();
            let step =
                (delta * alpha.clamp(0.0, 1.0)).clamp_length_max(cfg.max_translation_speed * dt);
            root.translation += step;
        }
        if cfg.warp_rotation {
            let dyaw = crate::shortest_yaw_delta(ctx.world_rot, target.target_rot);
            let max_dyaw = cfg.max_rotation_speed_rad * dt;
            root.yaw_delta += (dyaw * alpha.clamp(0.0, 1.0)).clamp(-max_dyaw, max_dyaw);
        }
        target.time_remaining_s = (target.time_remaining_s - dt).max(0.0);
        if target.time_remaining_s <= 1e-5 {
            target.active = false;
            if inst.history.config().root_bone_recovery_time_s > 1e-6 {
                let mesh_inv = ctx.mesh_to_world.inverse();
                let residual_pos = if cfg.warp_translation {
                    let world_residual =
                        (target.target_pos - ctx.world_pos).as_vec3() - root.translation;
                    mesh_inv * world_residual
                } else {
                    glam::Vec3::ZERO
                };
                let residual_rot = if cfg.warp_rotation {
                    let dyaw = crate::shortest_yaw_delta(ctx.world_rot, target.target_rot)
                        - root.yaw_delta;
                    (mesh_inv * glam::Quat::from_rotation_y(dyaw) * ctx.mesh_to_world).normalize()
                } else {
                    glam::Quat::IDENTITY
                };
                inst.history
                    .inject_root_offset(residual_pos.clamp_length_max(0.5), residual_rot);
            }
        }
    }

    pub(super) fn emit_footsteps(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        from: usize,
        fraction: f32,
    ) {
        let Some((i, names)) = &self.footsteps else {
            return;
        };
        if !inst.last_update.active.contains(*i)
            || inst.last_update.newly_relevant.contains(*i)
            || ctx.bank.poses.is_empty()
        {
            return;
        }
        let advance = inst.playback_frames(ctx);
        let crossed = (fraction + advance).floor() as usize;
        if crossed == 0 {
            return;
        }
        let clip = ctx.bank.clip_range_of(from);
        let to_end = clip.end - from;
        let count = crossed.saturating_add(1);
        let wrap = if ctx.bank.is_looped(from) {
            count.saturating_sub(to_end)
        } else {
            0
        };
        let samples = ctx.bank.poses[from..clip.end]
            .iter()
            .take(count)
            .chain(ctx.bank.poses[clip].iter().cycle().take(wrap));
        inst.program.clocks.footsteps(
            &self.nodes[*i].name,
            names,
            samples,
            inst.mirrored,
            fraction,
            advance,
        );
    }

    pub(super) fn update_foot_locks(
        &self,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
        grounded: bool,
        playing: bool,
    ) {
        let mut planted = ctx
            .bank
            .poses
            .get(inst.current_sample)
            .map_or([false; 2], |p| p.planted);
        if inst.mirrored {
            planted.swap(0, 1);
        }
        if grounded
            && playing
            && self
                .feet
                .is_some_and(|id| inst.last_update.active.contains(id))
            && matches!(
                inst.graph.state,
                crate::AnimState::IDLE | crate::AnimState::WALK | crate::AnimState::RUN
            )
        {
            FootIkTrait::update_locks(ctx, inst, planted);
        } else {
            inst.foot_lock_world = [None; 2];
            inst.foot_lock_blend = [0.; 2];
        }
    }
}
