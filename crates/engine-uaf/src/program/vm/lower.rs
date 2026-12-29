//! Graph lowering: walks active relevant UAF nodes into a flat stack-machine task list.

use super::{EvaluationVm, Task, Work};
use crate::program::*;

impl EvaluationVm {
    pub(super) fn lower(
        &mut self,
        graph: &EvaluationGraph,
        inst: &mut UafInstance,
    ) -> EvaluationStats {
        let mut stats = EvaluationStats {
            active: std::mem::take(&mut inst.last_evaluation.active),
            newly_relevant: std::mem::take(&mut inst.last_evaluation.newly_relevant),
            ..Default::default()
        };
        stats.active.clear(graph.nodes.len());
        let signals = inst.program.signals;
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
            match node.op {
                Op::Operation(i) => {
                    self.pending.push(Work::Run(Task::Operation(i)));
                    for input in edges.iter().rev() {
                        self.pending.push(Work::Run(Task::Push));
                        self.pending.push(Work::Visit(input.child));
                    }
                    continue;
                }
                Op::MotionMatch => self.tasks.push(Task::MotionMatch),
                Op::Previous => self.tasks.push(Task::Previous),
                Op::Reference => self.tasks.push(Task::Reference),
                Op::Sequence(clock) => {
                    let seq = &graph.sequences[clock];
                    let t = inst.program.clocks.states[clock].frame;
                    let a = (t.floor() as usize).min(seq.len - 1);
                    self.tasks.push(Task::Sequence(mover::Sample {
                        a: seq.start + a,
                        b: seq.start
                            + if seq.looping {
                                (a + 1) % seq.len
                            } else {
                                (a + 1).min(seq.len - 1)
                            },
                        t: t.fract() as f32,
                        mirrored: inst.mirrored,
                    }));
                    if !seq.tracks.is_empty() {
                        self.tasks.push(Task::Tracks(clock));
                    }
                }
                Op::Mover(_) => {
                    if let Some(sample) = signals.motion {
                        self.tasks.push(Task::Sequence(sample));
                    }
                }
                Op::Branch(slot) => {
                    if self.lower_branch(graph, inst, slot, edges) {
                        continue;
                    }
                }
                Op::PoseHistory(_, hist_idx) => {
                    if !graph.history_nodes[hist_idx].curve_channels.is_empty() {
                        self.pending
                            .push(Work::Run(Task::CapturePoseHistory(hist_idx)));
                    }
                }
                Op::InteractionAlign(_, _) | Op::Steering(_, _) => {}
                Op::OffsetRootBone(_, idx) => {
                    self.pending.push(Work::Run(Task::OffsetRootBone(idx)));
                }
                Op::StrafeWarping(_, idx) => {
                    self.pending.push(Work::Run(Task::StrafeWarping(idx)));
                }
                Op::InjectionSite(_, idx) => {
                    if inst
                        .program
                        .injections
                        .as_ref()
                        .and_then(|s| s.slots.get(idx))
                        .and_then(Option::as_ref)
                        .is_some_and(|slot| slot.is_live())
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
                    let enabled = match modifier {
                        Modifier::Inertialize => signals.inertializing,
                        Modifier::FootIk => signals.grounded,
                        Modifier::UpperBody => signals.overlay,
                        Modifier::DoubleJump => inst.graph.state == AnimState::DOUBLE_JUMP,
                        Modifier::Hit => signals.hit > 0.,
                    };
                    if enabled {
                        self.pending.push(Work::Run(Task::Modify(modifier)));
                    }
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
