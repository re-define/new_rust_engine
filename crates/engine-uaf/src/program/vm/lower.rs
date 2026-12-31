//! Graph lowering: walks active relevant UAF nodes into a flat stack-machine task list.

use super::{EvaluationVm, Task, Work};
use crate::program::*;

impl EvaluationVm {
    pub(super) fn lower(
        &mut self,
        graph: &EvaluationGraph,
        ctx: &UafEvalContext,
        inst: &mut UafInstance,
    ) -> EvaluationStats {
        let mut stats = EvaluationStats {
            active: std::mem::take(&mut inst.last_evaluation.active),
            newly_relevant: std::mem::take(&mut inst.last_evaluation.newly_relevant),
            ..Default::default()
        };
        stats.active.clear(graph.nodes.len());
        let mut depth = 0;
        self.tasks.clear();
        self.pending.clear();
        self.pending.push(Work::Visit(graph.root));
        while let Some(work) = self.pending.pop() {
            let id = match work {
                Work::Run(task) => {
                    match task {
                        Task::Push => {
                            depth += 1;
                            stats.blend_depth = stats.blend_depth.max(depth);
                        }
                        Task::Blend(..) | Task::BranchRecord(_) => depth -= 1,
                        Task::Operation(i) => depth -= graph.operations[i].inputs.len(),
                        _ => {}
                    }
                    self.tasks.push(task);
                    continue;
                }
                Work::Visit(id) => id,
            };
            let node = &graph.nodes[id];
            if stats.active.contains(id) {
                self.tasks.push(Task::Restore(
                    node.cache.expect("shared node has a cache slot"),
                ));
                stats.cache_hits += 1;
                continue;
            }
            stats.active.set(id, true);
            if let Some(slot) = node.cache {
                self.pending.push(Work::Run(Task::Cache(slot)));
            }
            for i in node.decorators.clone().rev() {
                self.pending.push(Work::Run(Task::Decorator(i)));
            }
            let edges = inst.program.walk.children(id);
            if self.lower_op(graph, inst, ctx, node.op, edges) {
                continue;
            }
            if let Some((first, layers)) = edges.split_first() {
                for layer in layers.iter().rev() {
                    self.pending.push(Work::Run(Task::Blend(
                        layer.alpha,
                        layer.mask,
                        layer.additive,
                        layer.rotation_space,
                    )));
                    self.pending.push(Work::Visit(layer.child));
                    self.pending.push(Work::Run(Task::Push));
                }
                self.pending.push(Work::Visit(first.child));
            }
        }
        debug_assert_eq!(depth, 0);
        stats
    }

    /// Emit tasks for `op`. Returns `true` when child edges have already been scheduled.
    fn lower_op(
        &mut self,
        graph: &EvaluationGraph,
        inst: &UafInstance,
        ctx: &UafEvalContext,
        op: Op,
        edges: &[walk::Edge],
    ) -> bool {
        let signals = inst.program.signals;
        match op {
            Op::Operation(i) => {
                self.pending.push(Work::Run(Task::Operation(i)));
                for input in edges.iter().rev() {
                    self.pending.push(Work::Run(Task::Push));
                    self.pending.push(Work::Visit(input.child));
                }
                return true;
            }
            Op::MotionMatch => self.tasks.push(
                mover::Sample::matched(ctx.bank, inst).map_or(Task::HoldPrevious, Task::Sequence),
            ),
            Op::Previous => self.tasks.push(Task::Previous),
            Op::Reference => self.tasks.push(Task::Reference),
            Op::Sequence(clock) => {
                let seq = &graph.sequences[clock];
                let frame = inst.program.clocks.states[clock].frame;
                self.tasks
                    .push(Task::Sequence(mover::Sample::from_clip_frame(
                        seq.start,
                        seq.len,
                        seq.looping,
                        frame,
                        inst.mirrored,
                    )));
                if !seq.tracks.is_empty() {
                    self.tasks.push(Task::Tracks(clock));
                }
            }
            Op::Mover(_) => {
                if let Some(sample) = signals.motion {
                    self.tasks.push(Task::Sequence(sample));
                }
            }
            Op::Branch(slot) => return self.lower_branch(graph, inst, slot, edges),
            Op::PoseHistory(_, hist_idx) => {
                if !graph.history_nodes[hist_idx].curve_channels.is_empty() {
                    self.pending
                        .push(Work::Run(Task::CapturePoseHistory(hist_idx)));
                }
            }
            Op::InteractionAlign(_, _) | Op::Steering(_, _) => {}
            Op::OffsetRootBone(_, idx) => self.pending.push(Work::Run(Task::OffsetRootBone(idx))),
            Op::StrafeWarping(_, idx) => self.pending.push(Work::Run(Task::StrafeWarping(idx))),
            Op::InjectionSite(_, idx) => {
                if inst
                    .program
                    .injections
                    .as_ref()
                    .and_then(|s| s.slots.get(idx))
                    .and_then(Option::as_ref)
                    .is_some_and(|slot| slot.belongs_to(graph, inst.entity) && slot.is_live())
                {
                    self.pending.push(Work::Run(Task::InjectionSite(idx)));
                }
            }
            Op::Traversal(_) => {
                if let Some(sample) = signals.traversal {
                    self.tasks.push(Task::Traversal(sample));
                }
            }
            Op::Modify(_, modifier) => {
                // Freeze pure corrections with the sample cursor. Later recovery
                // cannot read the actor's new phase or the next physics reply.
                let step = match modifier {
                    Modifier::Inertialize if signals.inertializing => Task::Inertialize,
                    Modifier::FootIk if signals.grounded => {
                        let (hip, bend) = FootIkTrait::adjustments(ctx, inst);
                        if let Some(bend) = bend {
                            self.pending
                                .push(Work::Run(Task::Legs(bend, ctx.leg_bone_lengths)));
                        }
                        if hip == glam::Vec3::ZERO {
                            return false;
                        }
                        Task::Hip(hip)
                    }
                    Modifier::UpperBody if signals.overlay => {
                        Task::Overlay(UpperBodyOverlayTrait::wave(inst))
                    }
                    Modifier::DoubleJump if inst.graph.state == AnimState::DOUBLE_JUMP => {
                        Task::DoubleJump(inst.graph.time)
                    }
                    Modifier::Hit if signals.hit > 0. => Task::Hit(signals.hit),
                    _ => return false,
                };
                self.pending.push(Work::Run(step));
            }
            Op::Blend {
                dynamic: Some(slot),
                ..
            } if inst.program.layers.as_ref().is_some_and(|s| {
                s.entries
                    .iter()
                    .any(|p| p.id.stack == slot && p.needs_pose())
                    || s.overflow_blends
                        .get(slot)
                        .and_then(Option::as_ref)
                        .is_some()
            }) =>
            {
                self.pending.push(Work::Run(Task::Layers(slot)));
            }
            Op::Blend { .. } | Op::Decorate(_) => {}
        }
        false
    }

    fn lower_branch(
        &mut self,
        graph: &EvaluationGraph,
        inst: &UafInstance,
        slot: usize,
        edges: &[walk::Edge],
    ) -> bool {
        let route = &inst.program.routes[slot];
        if edges.is_empty() {
            self.tasks.push(Task::Reference);
            return false;
        }
        if route.has_ready_capture() {
            self.pending.push(Work::Run(Task::BranchApplyCapture(slot)));
            return false;
        }
        if !route.is_capturing_source() {
            return false;
        }
        let target_node = graph.branches[slot].inputs[route.blend.target];
        if !edges.iter().any(|e| e.child == target_node) {
            return false;
        }
        let mut sum = 0.0f32;
        self.sources_scratch.clear();
        for (idx, (&child, &w)) in graph.branches[slot]
            .inputs
            .iter()
            .zip(&route.weights)
            .enumerate()
        {
            if idx != route.blend.target && w > 0. {
                sum += w;
                self.sources_scratch.push(walk::Edge {
                    child,
                    alpha: w / sum,
                    mask: Mask::FullBody,
                    additive: false,
                    rotation_space: route.blend.rotation_space,
                });
            }
        }
        if let Some((first_src, rest_src)) = self.sources_scratch.split_first() {
            self.pending.push(Work::Run(Task::BranchRecord(slot)));
            self.pending.push(Work::Visit(target_node));
            self.pending.push(Work::Run(Task::Push));
            for layer in rest_src.iter().rev() {
                self.pending.push(Work::Run(Task::Blend(
                    layer.alpha,
                    layer.mask,
                    layer.additive,
                    layer.rotation_space,
                )));
                self.pending.push(Work::Visit(layer.child));
                self.pending.push(Work::Run(Task::Push));
            }
            self.pending.push(Work::Visit(first_src.child));
            return true;
        }
        false
    }
}
