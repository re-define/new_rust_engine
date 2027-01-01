//! Nested subgraphs, clip injection and dynamic layers share the caller's
//! demand boundary but own separate clocks, poses and evaluation statistics.

use super::super::compose::{apply_dead_blend, composite, merge_sub_stats};
use super::*;

impl EvaluationVm {
    pub(super) fn eval_injection_site(
        &mut self,
        frame: &EvalFrame<'_, '_>,
        inst: &mut UafInstance,
        site_idx: usize,
        stats: &mut EvaluationStats,
    ) {
        let site_def = &frame.graph.injection_sites[site_idx];
        let Some(slot) = inst
            .program
            .injections
            .as_mut()
            .and_then(|s| s.slots.get_mut(site_idx))
            .and_then(Option::as_mut)
        else {
            return;
        };
        if let Some(src) = slot.source.as_mut() {
            let target = self.poses.stack_slot(frame.depth, frame.bones);
            match src {
                injection::InjectedSource::Subgraph {
                    graph: sub_graph,
                    instance,
                } => {
                    let nested = self.nested.get_or_insert_with(Default::default);
                    nested.evaluate_graph(sub_graph, None, frame.stack, frame.ctx, instance);
                    merge_sub_stats(stats, &instance.last_evaluation, frame.depth);
                    target.copy_from(&instance.current_pose);
                }
                injection::InjectedSource::Clip {
                    start,
                    len,
                    looping,
                    frame: clip_frame,
                    pose,
                    prev_pose,
                    prev_dt,
                    ..
                } => {
                    std::mem::swap(pose, prev_pose);
                    *prev_dt = frame.ctx.dt.max(1.0 / 120.0);
                    let sample = mover::Sample::from_clip_frame(
                        *start,
                        *len,
                        *looping,
                        *clip_frame,
                        inst.mirrored,
                    );
                    pose.values.reset(&frame.graph.schema);
                    sample_pose(
                        frame.ctx.bank,
                        sample.a,
                        sample.b,
                        sample.t,
                        sample.mirrored,
                        pose,
                        BoneDemand::default(),
                    );
                    stats.samples += 1;
                    stats.sampled_rotations += frame.bones;
                    target.copy_from(pose);
                }
            }
            if slot.weight > 1e-5 {
                let mut blend_ctx = BlendCtx {
                    graph: frame.graph,
                    bank: frame.ctx.bank,
                    demand: BoneDemand::default(),
                    blended: &mut stats.blended_rotations,
                    mesh_a: &mut self.mesh_a,
                    mesh_b: &mut self.mesh_b,
                };
                combine(
                    &mut blend_ctx,
                    &inst.current_pose,
                    target,
                    BlendSpec {
                        map: WeightMap::Uniform(slot.weight),
                        mask: site_def.mask,
                        additive: site_def.additive,
                        rotation_space: crate::BlendRotationSpace::Local,
                    },
                );
                std::mem::swap(&mut inst.current_pose, target);
            }
        }
        if let Some(cap) = slot.dead_blend.as_ref() {
            apply_dead_blend(
                cap,
                slot.dead_elapsed,
                slot.dead_duration,
                &mut inst.current_pose,
            );
        }
    }

    pub(super) fn eval_layers(
        &mut self,
        frame: &EvalFrame<'_, '_>,
        inst: &mut UafInstance,
        slot: usize,
        stats: &mut EvaluationStats,
    ) {
        let Some(layers) = inst.program.layers.as_mut() else {
            return;
        };
        let nested = self.nested.get_or_insert_with(Default::default);
        if layers
            .entries
            .iter()
            .any(|p| p.id.stack == slot && p.replacement.is_some())
        {
            self.poses
                .stack_slot(frame.depth + 1, frame.bones)
                .copy_from(&inst.current_pose);
        }
        for entry in &mut layers.entries {
            if entry.id.stack != slot || !entry.needs_pose() {
                continue;
            }
            let spec = &frame.graph.stacks[slot].actions[entry.action];
            nested.evaluate_graph(
                &spec.graph,
                None,
                frame.stack,
                frame.ctx,
                &mut entry.instance,
            );
            merge_sub_stats(stats, &entry.instance.last_evaluation, frame.depth);
            let target = self.poses.stack_slot(frame.depth, frame.bones);
            target.copy_from(&entry.instance.current_pose);
            let (scratch, base) = self.poses.stack_mut().split_at_mut(frame.depth + 1);
            let target = &mut scratch[frame.depth];
            let mut blend_ctx = BlendCtx {
                graph: frame.graph,
                bank: frame.ctx.bank,
                demand: BoneDemand::default(),
                blended: &mut stats.blended_rotations,
                mesh_a: &mut self.mesh_a,
                mesh_b: &mut self.mesh_b,
            };
            composite(
                &mut blend_ctx,
                entry,
                spec,
                &inst.current_pose,
                target,
                base.first(),
            );
            std::mem::swap(&mut inst.current_pose, target);
        }
        if let Some(Some(overflow)) = layers.overflow_blends.get(slot) {
            apply_dead_blend(
                &overflow.capture,
                overflow.elapsed,
                overflow.duration,
                &mut inst.current_pose,
            );
        }
    }
}
