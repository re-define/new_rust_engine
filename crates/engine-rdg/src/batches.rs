//! Multi-queue RDG scheduler: two-pass EDF windows and monotonic multi-wave Fork/Join across
//! Graphics, AsyncCompute (with optional Compute RayQuery), and dedicated Transfer queues,
//! plus per-subresource/per-usage cross-queue epilogue transition planning.
use super::*;
use engine_core::system_graph::Dependencies;

/// Exact subresource + target usage transition required at a cross-queue batch epilogue
/// (fixes whole-image & hardcoded `ShaderReadOnlyOptimal` epilogue limitation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EpilogueImageTransition {
    pub id: RdgImageId,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub target_usage: RdgUsage,
}

impl EpilogueImageTransition {
    fn from_access(a: RdgImageAccess) -> Self {
        Self {
            id: a.id,
            base_mip: a.base_mip,
            mip_count: a.mip_count,
            base_layer: a.base_layer,
            layer_count: a.layer_count,
            target_usage: a.usage,
        }
    }
}

pub(super) struct BatchPlan {
    pub queue: RhiQueueKind,
    pub pass_indices: Vec<usize>,
    pub wait_batches: Vec<(usize, StageFlags)>,
    pub needs_signal: bool,
    pub epilogue_read_images: Vec<EpilogueImageTransition>,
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

/// Explicit cross-queue synchronization fence record emitted by two-pass monotonic Fork/Join analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CrossQueueWaveFence {
    pub fork_pass: usize,
    pub join_pass: usize,
    pub offload_batch: usize,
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

struct OffloadWave {
    queue: RhiQueueKind,
    /// Graphics ordinal `g_fork` after which this wave forks (must complete before offload runs).
    fork: usize,
    /// Graphics ordinal `g_join` that must wait for this wave (`fork + 1 < join` guarantees overlap!).
    join: usize,
    members: Vec<usize>,
    has_acceleration: bool,
    /// Direct producer waves on the other offload queue, in creation order after deduplication.
    wait_waves: Vec<usize>,
    /// Earliest dependent wave on the other queue. Its fork bounds any later merge into this wave.
    first_consumer: Option<usize>,
}

fn compute_edf_windows(
    offload_queue: &[Option<RhiQueueKind>],
    deps: &Dependencies,
    graphics: &mut Vec<usize>,
    candidates: &mut Vec<usize>,
    earliest: &mut [usize],
    latest: &mut [usize],
) {
    let n = offload_queue.len();
    graphics.clear();
    candidates.clear();
    // Forward pass: latest transitive graphics producer ordinal.
    for i in 0..n {
        if offload_queue[i].is_some() {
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
    // Backward pass: earliest transitive graphics consumer ordinal.
    for &i in candidates.iter().rev() {
        latest[i] = deps
            .successors(i)
            .iter()
            .map(|&s| latest[s])
            .min()
            .unwrap_or(n);
    }

    // Sort candidates by Earliest Deadline First `(latest[i], earliest[i], i)`.
    // Since any DAG edge `p -> c` implies `latest[p] <= latest[c]`, `earliest[p] <= earliest[c]`,
    // and `p < c`, this key is guaranteed to be a valid topological order while keeping
    // earlier-joining waves (e.g. RayScene TLAS before RayShadows, MegaLights before Direct)
    // ahead of later-joining waves (e.g. RadianceTrace overlapping Direct + WorldCache).
    candidates.sort_unstable_by_key(|&i| (latest[i], earliest[i], i));
}

/// A wave is submitted in (fork, creation index) order. EDF guarantees nondecreasing
/// join ordinals even across queues, including external outputs clamped to the last join.
fn select_wave(
    waves: &mut Vec<OffloadWave>,
    last: &mut Option<usize>,
    queue: RhiQueueKind,
    mut fork: usize,
    join: usize,
    last_producer: Option<usize>,
) -> usize {
    if let Some(producer) = last_producer {
        // The opposite queue also has monotonic forks, so its last producer bounds all others.
        fork = fork.max(waves[producer].fork);
    }
    if let Some(index) = *last {
        let previous = &waves[index];
        debug_assert!(previous.join <= join);
        let split_compute = queue == RhiQueueKind::AsyncCompute
            && (fork > previous.fork
                || join >= previous.join + 2
                || (join > previous.join && previous.has_acceleration));
        fork = fork.max(previous.fork);
        // Never fold a consumer into a wave created before its producer (T -> C -> T),
        // or delay a producer past an already scheduled consumer on the other queue.
        if !split_compute
            && fork + 1 < previous.join
            && last_producer.is_none_or(|source| source < index)
            && previous
                .first_consumer
                .is_none_or(|target| fork <= waves[target].fork)
        {
            waves[index].fork = fork;
            return index;
        }
    }
    // Every contributing fork belongs to a valid window with join <= this deadline.
    debug_assert!(fork + 1 < join);
    let index = waves.len();
    *last = Some(index);
    waves.push(OffloadWave {
        queue,
        fork,
        join,
        members: Vec::new(),
        has_acceleration: false,
        wait_waves: Vec::new(),
        first_consumer: None,
    });
    index
}

// A single workgroup that only initializes buffers is too small to hide a
// fork and a join. Keep the normal EDF window for indirect work, image
// processing, acceleration queries, and any pass that consumes GPU inputs.
fn is_single_group_init(pass: &GpuSystem, buffers: &[RdgBufferRange]) -> bool {
    !pass.pinned
        && pass.image_accesses.is_empty()
        && !pass.buffer_accesses.is_empty()
        && matches!(
            pass.kind,
            GpuCommand::Dispatch {
                size: DispatchSize::Groups([1, 1, 1]),
                reads_tlas: false,
                ..
            }
        )
        && pass
            .buffer_slice(buffers)
            .iter()
            .all(|a| a.usage == RdgBufferUsage::ComputeStorageWrite)
}

/// Keep independent monotonic fork cursors. Inlining changes Graphics ordinals, so
/// recompute both windows and wave membership whenever any candidate falls back.
fn place_multi_wave(
    mut offload_queue: Vec<Option<RhiQueueKind>>,
    pass_buffers: &[RdgBufferRange],
    systems: &[GpuSystem],
    deps: &Dependencies,
) -> (Vec<usize>, Vec<OffloadWave>) {
    let n = offload_queue.len();
    let mut graphics = Vec::with_capacity(n);
    let mut earliest = vec![0usize; n];
    let mut latest = vec![n; n];
    let mut candidates = Vec::new();
    let mut owner: Vec<Option<usize>> = vec![None; n];
    let mut producers = Vec::new();

    loop {
        compute_edf_windows(
            &offload_queue,
            deps,
            &mut graphics,
            &mut candidates,
            &mut earliest,
            &mut latest,
        );

        let mut waves: Vec<OffloadWave> = Vec::new();
        let mut changed = false;
        let mut async_last = None;
        let mut transfer_last = None;
        owner.fill(None);
        let final_gfx = graphics.len().saturating_sub(1);

        for &i in &candidates {
            let q = offload_queue[i].unwrap();
            // Even external-only readbacks must join before the frame completion signal.
            let join = latest[i].min(final_gfx);
            let gap = earliest[i] + 1;
            if gap >= join
                || (gap + 1 == join && is_single_group_init(&systems[graphics[gap]], pass_buffers))
            {
                // No overlapping graphics work between producer and consumer -> keep on Graphics.
                offload_queue[i] = None;
                changed = true;
                continue;
            }
            let last = match q {
                RhiQueueKind::Transfer => &mut transfer_last,
                _ => &mut async_last,
            };
            producers.extend(
                deps.predecessors(i)
                    .iter()
                    .filter_map(|&p| owner[p])
                    .filter(|&source| waves[source].queue != q),
            );
            let wi = select_wave(
                &mut waves,
                last,
                q,
                earliest[i],
                join,
                producers.iter().copied().max(),
            );
            owner[i] = Some(wi);
            for &source in &producers {
                waves[source].first_consumer.get_or_insert(wi);
            }
            let wave = &mut waves[wi];
            wave.members.push(i);
            wave.has_acceleration |= matches!(systems[i].kind, GpuCommand::Acceleration(_));
            wave.wait_waves.append(&mut producers);
        }
        if !changed {
            for wave in &mut waves {
                wave.wait_waves.sort_unstable();
                wave.wait_waves.dedup();
            }
            return (graphics, waves);
        }
    }
}

fn offload_queue_for(system: &GpuSystem, debug: RdgDebugConfig) -> Option<RhiQueueKind> {
    match system.queue {
        RdgQueue::Graphics => None,
        RdgQueue::AsyncCompute if debug.enable_async_compute => match system.kind {
            GpuCommand::Dispatch { reads_tlas, .. }
                if !reads_tlas || debug.enable_compute_ray_query =>
            {
                Some(RhiQueueKind::AsyncCompute)
            }
            GpuCommand::Acceleration(_) if debug.enable_compute_ray_query => {
                Some(RhiQueueKind::AsyncCompute)
            }
            GpuCommand::FillBuffer { .. } | GpuCommand::CopyBuffer { .. } => {
                Some(RhiQueueKind::AsyncCompute)
            }
            _ => None,
        },
        RdgQueue::Transfer if debug.enable_transfer_queue => match system.kind {
            GpuCommand::FillBuffer { .. }
            | GpuCommand::CopyBuffer { .. }
            | GpuCommand::CopyImageToBuffer { .. } => Some(RhiQueueKind::Transfer),
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn schedule_batches(
    systems: &[GpuSystem],
    pass_images: &[RdgImageAccess],
    pass_buffers: &[RdgBufferRange],
    deps: &Dependencies,
    debug: RdgDebugConfig,
) -> (Vec<BatchPlan>, usize, usize, CrossQueueFencePlan) {
    let initial: Vec<Option<RhiQueueKind>> = systems
        .iter()
        .map(|s| offload_queue_for(s, debug))
        .collect();
    if initial.iter().any(Option::is_some) {
        let (graphics, waves) = place_multi_wave(initial, pass_buffers, systems, deps);
        if !waves.is_empty() {
            return materialize_batches(systems, pass_images, pass_buffers, &graphics, waves);
        }
    }
    (
        vec![BatchPlan::new(
            RhiQueueKind::Graphics,
            (0..systems.len()).collect(),
        )],
        0,
        0,
        CrossQueueFencePlan::default(),
    )
}

fn materialize_batches(
    systems: &[GpuSystem],
    pass_images: &[RdgImageAccess],
    pass_buffers: &[RdgBufferRange],
    graphics: &[usize],
    mut waves: Vec<OffloadWave>,
) -> (Vec<BatchPlan>, usize, usize, CrossQueueFencePlan) {
    use RhiQueueKind::{AsyncCompute, Graphics, Transfer};

    // Collect every unique Graphics split point:
    // - After `wave.fork` (so `wave.fork` is the last pass of a signaling Graphics batch)
    // - Before `wave.join` (so `wave.join` is the first pass of a waiting Graphics batch)
    let mut split_points: Vec<usize> = Vec::with_capacity(waves.len() * 2 + 2);
    split_points.push(0);
    split_points.push(graphics.len());
    for w in &waves {
        split_points.push(w.fork + 1);
        split_points.push(w.join);
    }
    split_points.sort_unstable();
    split_points.dedup();

    // Build interleaved Graphics and Offload batches in strict causal submission order:
    // 1. Emit each Graphics segment `[seg_start..seg_end)`.
    // 2. Attach all Join waits whose `wave.join == seg_start` to that Graphics segment.
    // 3. After emitting the Graphics segment ending at `wave.fork + 1`, immediately emit
    //    every Offload wave whose `wave.fork + 1 == seg_end` waiting on that Graphics batch!
    let mut batches: Vec<BatchPlan> = Vec::with_capacity(split_points.len() + waves.len());
    let mut wave_batch_idx: Vec<Option<usize>> = vec![None; waves.len()];
    let mut wave_join_stages: Vec<StageFlags> = vec![StageFlags::ALL_COMMANDS; waves.len()];
    let mut async_count = 0usize;
    let mut transfer_count = 0usize;

    for seg in split_points.windows(2) {
        let (seg_start, seg_end) = (seg[0], seg[1]);
        if seg_start >= seg_end {
            continue;
        }
        let gfx_batch_idx = batches.len();
        let mut gfx = BatchPlan::new(Graphics, graphics[seg_start..seg_end].to_vec());

        // Attach any waves joining at `seg_start`.
        for (wi, w) in waves.iter().enumerate() {
            if w.join == seg_start {
                let off_idx = wave_batch_idx[wi]
                    .expect("monotonic Fork < Join guarantees offload batch emitted before join");
                gfx.wait_batches.push((off_idx, wave_join_stages[wi]));
            }
        }

        batches.push(gfx);

        // Emit each forking offload wave immediately after its producer Graphics batch.
        for (wi, w) in waves
            .iter_mut()
            .enumerate()
            .filter(|(_, w)| w.fork + 1 == seg_end)
        {
            batches[gfx_batch_idx].needs_signal = true;
            let off_idx = batches.len();
            wave_batch_idx[wi] = Some(off_idx);
            match w.queue {
                AsyncCompute => async_count += w.members.len(),
                Transfer => transfer_count += w.members.len(),
                Graphics => {}
            }
            let mut off = BatchPlan::new(w.queue, std::mem::take(&mut w.members));
            off.needs_signal = true;

            // Compute exact per-subresource/usage cross-queue epilogue transitions & wait stages.
            let join_stages = handoff(
                systems,
                pass_images,
                pass_buffers,
                &graphics[w.join..],
                &mut batches[gfx_batch_idx],
                &mut off,
            );
            wave_join_stages[wi] = join_stages;

            let wait_stage = offload_wait_stage(w.queue, &off.pass_indices, systems);
            off.wait_batches.push((gfx_batch_idx, wait_stage));

            for &source in &w.wait_waves {
                let producer =
                    wave_batch_idx[source].expect("cross-queue producers precede their consumers");
                off.wait_batches.push((producer, wait_stage));
            }

            batches.push(off);
        }
    }

    let fence_plan = CrossQueueFencePlan {
        waves: waves
            .iter()
            .zip(wave_batch_idx)
            .map(|(w, batch)| CrossQueueWaveFence {
                fork_pass: graphics[w.fork],
                join_pass: graphics[w.join],
                offload_batch: batch.expect("each wave has a graphics fork"),
            })
            .collect(),
    };

    (batches, async_count, transfer_count, fence_plan)
}

fn offload_wait_stage(queue: RhiQueueKind, members: &[usize], systems: &[GpuSystem]) -> StageFlags {
    if queue == RhiQueueKind::Transfer {
        return StageFlags::COPY;
    }
    let mut wait_stage = StageFlags::COMPUTE_SHADER;
    for &i in members {
        match systems[i].kind {
            GpuCommand::FillBuffer { .. } | GpuCommand::CopyBuffer { .. } => {
                wait_stage |= StageFlags::COPY;
            }
            GpuCommand::Acceleration(_) => {
                wait_stage |= StageFlags::ACCELERATION_STRUCTURE_BUILD;
            }
            GpuCommand::Dispatch {
                size: DispatchSize::Indirect { .. },
                ..
            } => {
                wait_stage |= StageFlags::DRAW_INDIRECT;
            }
            _ => {}
        }
    }
    wait_stage
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, entry: T) {
    if !list.contains(&entry) {
        list.push(entry);
    }
}

fn handoff(
    systems: &[GpuSystem],
    pass_images: &[RdgImageAccess],
    pass_buffers: &[RdgBufferRange],
    tail: &[usize],
    fork: &mut BatchPlan,
    offload: &mut BatchPlan,
) -> StageFlags {
    let mut written_images = HashSet::new();
    let mut read_image_ids = HashSet::new();
    let mut written_buffers = HashSet::new();
    let mut read_buffers = HashSet::new();

    for &i in &offload.pass_indices {
        for &a in systems[i].image_slice(pass_images) {
            if a.usage.is_write() {
                written_images.insert(a.id);
            } else if !written_images.contains(&a.id) {
                read_image_ids.insert(a.id);
                push_unique(
                    &mut fork.epilogue_read_images,
                    EpilogueImageTransition::from_access(a),
                );
            }
        }
        for &br in systems[i].buffer_slice(pass_buffers) {
            if br.usage.is_write() {
                written_buffers.insert(br.id);
            } else if !written_buffers.contains(&br.id) {
                read_buffers.insert(br.id);
                push_unique(&mut fork.epilogue_read_buffers, br.id);
            }
        }
    }

    let mut stages = StageFlags::NONE;
    if offload
        .pass_indices
        .iter()
        .any(|&i| matches!(systems[i].kind, GpuCommand::Acceleration(_)))
    {
        stages |= StageFlags::COMPUTE_SHADER | StageFlags::ACCELERATION_STRUCTURE_BUILD;
    }
    for &i in tail {
        for &a in systems[i].image_slice(pass_images) {
            if written_images.contains(&a.id)
                || (a.usage.is_write() && read_image_ids.contains(&a.id))
            {
                stages |= a.usage.rhi_state_for_queue(RhiQueueKind::Graphics).1;
                // Only transition the exact subresource & target usage on queues that support it
                // (Transfer-only queues cannot perform SHADER_READ_ONLY layout transitions).
                if !a.usage.is_write() && offload.queue != RhiQueueKind::Transfer {
                    push_unique(
                        &mut offload.epilogue_read_images,
                        EpilogueImageTransition::from_access(a),
                    );
                }
            }
        }
        for &br in systems[i].buffer_slice(pass_buffers) {
            if written_buffers.contains(&br.id)
                || (br.usage.is_write() && read_buffers.contains(&br.id))
            {
                stages |= br.usage.rhi_state_for_queue(RhiQueueKind::Graphics).0;
                if !br.usage.is_write() && offload.queue != RhiQueueKind::Transfer {
                    push_unique(&mut offload.epilogue_read_buffers, br.id);
                }
            }
        }
    }

    if stages.is_empty() {
        StageFlags::ALL_COMMANDS
    } else {
        stages
    }
}
