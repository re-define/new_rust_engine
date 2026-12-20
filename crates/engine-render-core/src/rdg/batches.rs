//! Graphics/compute placement. Each wave has a graphics producer, at least
//! one independent graphics command, and a graphics consumer joining it.
use super::*;
use engine_core::system_graph::Dependencies;

pub(super) struct BatchPlan {
    pub queue: RhiQueueKind,
    pub pass_indices: Vec<usize>,
    pub wait_batches: Vec<(usize, StageFlags)>,
    pub needs_signal: bool,
    pub epilogue_read_images: Vec<RdgImageId>,
    pub epilogue_read_buffers: Vec<RdgBufferId>,
}

impl BatchPlan {
    fn new(queue: RhiQueueKind, pass_indices: Vec<usize>) -> Self {
        Self {
            queue,
            pass_indices,
            wait_batches: Vec::new(),
            needs_signal: false,
            epilogue_read_images: Vec::new(),
            epilogue_read_buffers: Vec::new(),
        }
    }
}

struct Wave {
    fork: usize,
    join: usize,
    members: Vec<usize>,
}

fn place(mut async_system: Vec<bool>, deps: &Dependencies) -> (Vec<usize>, Vec<Wave>) {
    let n = async_system.len();
    let mut graphics = Vec::with_capacity(n);
    let mut earliest = vec![0usize; n];
    let mut latest = vec![n; n];
    let mut candidates = Vec::new();
    loop {
        graphics.clear();
        candidates.clear();
        // The fork/consumer bounds are transitive through other async work.
        for i in 0..n {
            if async_system[i] {
                candidates.push(i);
                earliest[i] = deps
                    .predecessors(i)
                    .iter()
                    .map(|&p| earliest[p])
                    .max()
                    .unwrap_or(0);
            } else {
                earliest[i] = graphics.len();
                latest[i] = graphics.len();
                graphics.push(i);
            }
        }
        for &i in candidates.iter().rev() {
            latest[i] = deps
                .successors(i)
                .iter()
                .map(|&s| latest[s])
                .min()
                .unwrap_or(n);
        }
        // The earliest join first. Equal joins preserve producer order. A
        // dependency can only move the producer's join earlier, never later.
        candidates.sort_unstable_by_key(|&i| (latest[i], i));
        let mut waves: Vec<Wave> = Vec::new();
        let mut changed = false;
        for &i in &candidates {
            let (fork, join) = (earliest[i], latest[i]);
            if join < graphics.len() {
                if let Some(last) = waves.last_mut()
                    && fork + 1 < last.join
                {
                    last.fork = last.fork.max(fork);
                    last.members.push(i);
                    continue;
                }
                let fork = waves.last().map_or(fork, |prev| fork.max(prev.join));
                if fork + 1 < join {
                    waves.push(Wave {
                        fork,
                        join,
                        members: vec![i],
                    });
                    continue;
                }
            }
            // Every failed iteration demotes at least one system. Rebuild all
            // graphics ordinals and windows, including those of other waves.
            async_system[i] = false;
            changed = true;
        }
        if !changed {
            return (graphics, waves);
        }
    }
}

/// Explicit cross-queue synchronization fence record emitted by two-pass Fork/Join analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrossQueueWaveFence {
    pub fork_batch: usize,
    pub compute_batch: usize,
    pub join_batch: usize,
    pub fork_pass: usize,
    pub join_pass: usize,
    pub compute_passes: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct CrossQueueFencePlan {
    pub waves: Vec<CrossQueueWaveFence>,
}

impl CrossQueueFencePlan {
    #[inline]
    pub fn fork_count(&self) -> usize {
        self.waves.len()
    }

    #[inline]
    pub fn join_count(&self) -> usize {
        self.waves.len()
    }
}

pub(super) fn schedule_batches(
    systems: &[GpuSystem],
    deps: &Dependencies,
    enabled: bool,
) -> (Vec<BatchPlan>, usize, CrossQueueFencePlan) {
    use RhiQueueKind::{AsyncCompute, Graphics};
    let eligible = |s: &GpuSystem| {
        s.queue == RdgQueue::AsyncCompute
            && matches!(
                s.kind,
                GpuCommand::Dispatch {
                    reads_tlas: false,
                    ..
                }
            )
    };
    if !enabled || !systems.iter().any(&eligible) {
        return (
            vec![BatchPlan::new(Graphics, (0..systems.len()).collect())],
            0,
            CrossQueueFencePlan::default(),
        );
    }
    let (graphics, waves) = place(systems.iter().map(eligible).collect(), deps);
    let mut batches = Vec::with_capacity(3 * waves.len() + 1);
    let mut fence_plan = CrossQueueFencePlan {
        waves: Vec::with_capacity(waves.len()),
    };
    let mut cursor = 0;
    let mut pending_join = Vec::new();
    let async_count = systems.len() - graphics.len();
    for wave in waves {
        let end = wave.fork + 1;
        let fork_index = batches.len();
        let compute_passes = wave.members.len();
        let mut fork = BatchPlan::new(Graphics, graphics[cursor..end].to_vec());
        fork.wait_batches = pending_join;
        fork.needs_signal = true;
        let mut compute = BatchPlan::new(AsyncCompute, wave.members);
        compute.needs_signal = true;
        let stages = handoff(systems, &graphics[wave.join..], &mut fork, &mut compute);
        let mut wait = StageFlags::COMPUTE_SHADER;
        if compute.pass_indices.iter().any(|&i| {
            matches!(
                systems[i].kind,
                GpuCommand::Dispatch {
                    size: DispatchSize::Indirect { .. },
                    ..
                }
            )
        }) {
            wait |= StageFlags::DRAW_INDIRECT;
        }
        compute.wait_batches.push((fork_index, wait));
        batches.push(fork);
        batches.push(compute);
        batches.push(BatchPlan::new(Graphics, graphics[end..wave.join].to_vec()));
        // The next fork is also the previous join. No empty submission.
        let join_batch = batches.len();
        fence_plan.waves.push(CrossQueueWaveFence {
            fork_batch: fork_index,
            compute_batch: fork_index + 1,
            join_batch,
            fork_pass: graphics[wave.fork],
            join_pass: graphics[wave.join],
            compute_passes,
        });
        pending_join = vec![(fork_index + 1, stages)];
        cursor = wave.join;
    }
    let mut tail = BatchPlan::new(Graphics, graphics[cursor..].to_vec());
    tail.wait_batches = pending_join;
    batches.push(tail);
    (batches, async_count, fence_plan)
}

fn handoff(
    systems: &[GpuSystem],
    tail: &[usize],
    fork: &mut BatchPlan,
    compute: &mut BatchPlan,
) -> StageFlags {
    let mut images = HashSet::new();
    let mut buffers = HashSet::new();
    for &i in &compute.pass_indices {
        for a in &systems[i].image_accesses {
            if a.usage.is_write() {
                images.insert(a.id);
            } else if !images.contains(&a.id) && !fork.epilogue_read_images.contains(&a.id) {
                fork.epilogue_read_images.push(a.id);
            }
        }
        for &(id, usage) in &systems[i].buffer_accesses {
            if usage.is_write() {
                buffers.insert(id);
            } else if !buffers.contains(&id) && !fork.epilogue_read_buffers.contains(&id) {
                fork.epilogue_read_buffers.push(id);
            }
        }
    }
    let mut stages = StageFlags::NONE;
    for &i in tail {
        for a in &systems[i].image_accesses {
            if images.contains(&a.id)
                || (a.usage.is_write() && fork.epilogue_read_images.contains(&a.id))
            {
                stages |= a.usage.vk_state_for_queue(RhiQueueKind::Graphics).1;
                if !a.usage.is_write() && !compute.epilogue_read_images.contains(&a.id) {
                    compute.epilogue_read_images.push(a.id);
                }
            }
        }
        for &(id, usage) in &systems[i].buffer_accesses {
            if buffers.contains(&id)
                || (usage.is_write() && fork.epilogue_read_buffers.contains(&id))
            {
                stages |= usage.vk_state_for_queue(RhiQueueKind::Graphics).0;
                if !usage.is_write() && !compute.epilogue_read_buffers.contains(&id) {
                    compute.epilogue_read_buffers.push(id);
                }
            }
        }
    }
    // A physical alias can be the only cross-queue consumer.
    if stages.is_empty() {
        StageFlags::ALL_COMMANDS
    } else {
        stages
    }
}
