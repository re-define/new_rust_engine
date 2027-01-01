//! Build each stack program with a single iterative walk. The compiler saves
//! its instructions. A live walk binds them directly into the worker's tasks.

use super::{EvaluationVm, Task};
use crate::program::*;

#[derive(Clone, Copy)]
pub(super) enum Instruction {
    Fixed(Task),
    Blend(usize),
    MotionMatch,
    Sequence(usize),
    Traversal,
    Mover,
    Injection(usize),
    Modify(Modifier),
    Layers(usize),
}

enum Work {
    Visit(usize),
    Emit(Instruction),
}

impl Work {
    fn fixed(task: Task) -> Self {
        Self::Emit(Instruction::Fixed(task))
    }
}

#[derive(Default)]
pub(super) struct Lowering {
    pending: Vec<Work>,
    sources_scratch: Vec<walk::Edge>,
}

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
        self.tasks.clear();
        let walk = &inst.program.walk;
        let emit = |instruction| bind(instruction, graph, ctx, inst, &mut self.tasks);
        if walk.path != walk::Path::Live {
            let template = graph.template.as_ref().expect("Update selected a template");
            stats.active.clone_from(&template.active);
            stats.blend_depth = template.blend_depth;
            stats.cache_hits = template.cache_hits;
            template.steps.iter().copied().for_each(emit);
        } else {
            self.lowering
                .schedule(graph, walk, &inst.program.routes, &mut stats, emit);
        }
        stats
    }
}

/// Freeze per-frame inputs at the same point for both execution paths. A
/// deferred recovery must not look up a later clock, IK reply or action.
#[inline]
fn bind(
    instruction: Instruction,
    graph: &EvaluationGraph,
    ctx: &UafEvalContext,
    inst: &UafInstance,
    tasks: &mut Vec<Task>,
) {
    let signals = &inst.program.signals;
    match instruction {
        Instruction::Fixed(task) => tasks.push(task),
        Instruction::Blend(index) => {
            tasks.push(blend(&inst.program.walk.snapshot(graph).edges[index]))
        }
        Instruction::MotionMatch => tasks.push(
            mover::Sample::matched(ctx.bank, inst).map_or(Task::HoldPrevious, Task::Sequence),
        ),
        Instruction::Sequence(clock) => {
            let seq = &graph.sequences[clock];
            tasks.push(Task::Sequence(mover::Sample::from_clip_frame(
                seq.start,
                seq.len,
                seq.looping,
                inst.program.clocks.states[clock].frame,
                inst.mirrored,
            )));
        }
        Instruction::Mover => {
            if let Some(sample) = signals.motion {
                tasks.push(Task::Sequence(sample));
            }
        }
        Instruction::Traversal => {
            if let Some(sample) = signals.traversal {
                tasks.push(Task::Traversal(sample));
            }
        }
        Instruction::Injection(idx) => {
            if inst
                .program
                .injections
                .as_ref()
                .and_then(|s| s.slots.get(idx))
                .and_then(Option::as_ref)
                .is_some_and(|slot| slot.belongs_to(graph, inst.entity) && slot.is_live())
            {
                tasks.push(Task::InjectionSite(idx));
            }
        }
        Instruction::Modify(modifier) => match modifier {
            Modifier::Inertialize if signals.inertializing => tasks.push(Task::Inertialize),
            Modifier::FootIk if signals.grounded => {
                let (hip, bend) = FootIkTrait::adjustments(ctx, inst);
                if hip != glam::Vec3::ZERO {
                    tasks.push(Task::Hip(hip));
                }
                if let Some(bend) = bend {
                    tasks.push(Task::Legs(bend, ctx.leg_bone_lengths));
                }
            }
            Modifier::UpperBody if signals.overlay => {
                tasks.push(Task::Overlay(UpperBodyOverlayTrait::wave(inst)))
            }
            Modifier::DoubleJump if inst.graph.state == AnimState::DOUBLE_JUMP => {
                tasks.push(Task::DoubleJump(inst.graph.time))
            }
            Modifier::Hit if signals.hit > 0. => tasks.push(Task::Hit(signals.hit)),
            _ => {}
        },
        Instruction::Layers(slot) => {
            if inst.program.layers.as_ref().is_some_and(|s| {
                s.entries
                    .iter()
                    .any(|p| p.id.stack == slot && p.needs_pose())
                    || s.overflow_blends
                        .get(slot)
                        .and_then(Option::as_ref)
                        .is_some()
            }) {
                tasks.push(Task::Layers(slot));
            }
        }
    }
}

fn blend(layer: &walk::Edge) -> Task {
    Task::Blend(
        layer.alpha,
        layer.mask,
        layer.additive,
        layer.rotation_space,
    )
}

fn schedule_layers(pending: &mut Vec<Work>, edges: &[walk::Edge], patch: Option<usize>) {
    if let Some((first, layers)) = edges.split_first() {
        for (offset, layer) in layers.iter().enumerate().rev() {
            pending.push(match patch {
                Some(start) => Work::Emit(Instruction::Blend(start + 1 + offset)),
                None => Work::fixed(blend(layer)),
            });
            pending.push(Work::Visit(layer.child));
            pending.push(Work::fixed(Task::Push));
        }
        pending.push(Work::Visit(first.child));
    }
}

impl Lowering {
    pub(super) fn schedule(
        &mut self,
        graph: &EvaluationGraph,
        walk: &walk::Walk,
        routes: &[branch::Route],
        stats: &mut EvaluationStats,
        mut emit: impl FnMut(Instruction),
    ) {
        stats.active.clear(graph.nodes.len());
        let mut depth = 0;
        self.pending.clear();
        self.pending.push(Work::Visit(graph.root));
        while let Some(work) = self.pending.pop() {
            let id = match work {
                Work::Emit(step) => {
                    match step {
                        Instruction::Fixed(Task::Push) => {
                            depth += 1;
                            stats.blend_depth = stats.blend_depth.max(depth);
                        }
                        Instruction::Fixed(Task::Blend(..) | Task::BranchRecord(_))
                        | Instruction::Blend(_) => depth -= 1,
                        Instruction::Fixed(Task::Operation(i)) => {
                            depth -= graph.operations[i].inputs.len()
                        }
                        _ => {}
                    }
                    emit(step);
                    continue;
                }
                Work::Visit(id) => id,
            };
            let node = &graph.nodes[id];
            if stats.active.contains(id) {
                emit(Instruction::Fixed(Task::Restore(
                    node.cache.expect("shared node has a cache slot"),
                )));
                stats.cache_hits += 1;
                continue;
            }
            stats.active.set(id, true);
            if let Some(slot) = node.cache {
                self.pending.push(Work::fixed(Task::Cache(slot)));
            }
            for i in node.decorators.clone().rev() {
                self.pending.push(Work::fixed(Task::Decorator(i)));
            }
            let edges = walk.children(id);
            match node.op {
                Op::Operation(i) => {
                    self.pending.push(Work::fixed(Task::Operation(i)));
                    for input in edges.iter().rev() {
                        self.pending.push(Work::fixed(Task::Push));
                        self.pending.push(Work::Visit(input.child));
                    }
                    continue;
                }
                Op::Branch(slot) => {
                    if self.lower_branch(graph, &routes[slot], slot, edges) {
                        continue;
                    }
                }
                Op::MotionMatch => emit(Instruction::MotionMatch),
                Op::Previous => emit(Instruction::Fixed(Task::Previous)),
                Op::Reference => emit(Instruction::Fixed(Task::Reference)),
                Op::Sequence(clock) => {
                    emit(Instruction::Sequence(clock));
                    if !graph.sequences[clock].tracks.is_empty() {
                        emit(Instruction::Fixed(Task::Tracks(clock)));
                    }
                }
                Op::Mover(_) if edges.is_empty() => emit(Instruction::Mover),
                Op::Traversal(_) if edges.is_empty() => emit(Instruction::Traversal),
                Op::PoseHistory(_, idx) => {
                    if !graph.history_nodes[idx].curve_channels.is_empty() {
                        self.pending
                            .push(Work::fixed(Task::CapturePoseHistory(idx)));
                    }
                }
                Op::OffsetRootBone(_, idx) => {
                    self.pending.push(Work::fixed(Task::OffsetRootBone(idx)))
                }
                Op::StrafeWarping(_, idx) => {
                    self.pending.push(Work::fixed(Task::StrafeWarping(idx)))
                }
                Op::InjectionSite(_, idx) => {
                    self.pending.push(Work::Emit(Instruction::Injection(idx)))
                }
                Op::Modify(_, modifier) => {
                    self.pending.push(Work::Emit(Instruction::Modify(modifier)))
                }
                Op::Blend {
                    dynamic: Some(slot),
                    ..
                } => self.pending.push(Work::Emit(Instruction::Layers(slot))),
                Op::Mover(_)
                | Op::Traversal(_)
                | Op::InteractionAlign(_, _)
                | Op::Steering(_, _)
                | Op::Blend { .. }
                | Op::Decorate(_) => {}
            }
            let patch = (walk.path == walk::Path::Reweighted).then(|| walk.spans[id].start);
            schedule_layers(&mut self.pending, edges, patch);
        }
        debug_assert_eq!(depth, 0);
    }

    fn lower_branch(
        &mut self,
        graph: &EvaluationGraph,
        route: &branch::Route,
        slot: usize,
        edges: &[walk::Edge],
    ) -> bool {
        if edges.is_empty() {
            self.pending.push(Work::fixed(Task::Reference));
            return false;
        }
        if route.has_ready_capture() {
            self.pending
                .push(Work::fixed(Task::BranchApplyCapture(slot)));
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
        if self.sources_scratch.is_empty() {
            return false;
        }
        self.pending.push(Work::fixed(Task::BranchRecord(slot)));
        self.pending.push(Work::Visit(target_node));
        self.pending.push(Work::fixed(Task::Push));
        schedule_layers(&mut self.pending, &self.sources_scratch, None);
        true
    }
}
