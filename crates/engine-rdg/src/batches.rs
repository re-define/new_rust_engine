//! Multi-queue RDG scheduler: true O(|V|) two-pass monotonic multi-wave Fork/Join across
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
pub struct CrossQueueWaveFence {
    pub fork_batch: usize,
    pub compute_batch: usize,
    pub join_batch: usize,
    pub fork_pass: usize,
    pub join_pass: usize,
    pub compute_passes: usize,
    pub queue: RhiQueueKind,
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
}

/// Two-pass monotonic multi-wave Fork/Join placement (UE 5.10 `AsyncComputeFences` algorithm):
///
/// 1. Forward pass computes `fork[i]` (latest graphics producer) for every offloaded pass.
/// 2. Backward pass computes `join[i]` (earliest graphics consumer) for every offloaded pass.
/// 3. Waves maintain **monotonic fork** (`fork[k] >= fork[k-1]`) and **monotonic join**
///    (`join[k] >= join[k-1]`), allowing Wave `k` to **Fork BEFORE Wave `k-1` Joins** for true
///    overlapping multi-wave execution without cyclic queue deadlocks!
fn place_multi_wave(
    mut offload_queue: Vec<Option<RhiQueueKind>>,
    systems: &[GpuSystem],
    deps: &Dependencies,
) -> (Vec<usize>, Vec<OffloadWave>) {
    let n = offload_queue.len();
    let mut graphics = Vec::with_capacity(n);
    let mut earliest = vec![0usize; n];
    let mut latest = vec![n; n];
    let mut candidates = Vec::new();

    loop {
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

        let mut waves: Vec<OffloadWave> = Vec::new();
        let mut changed = false;
        // Track monotonic (fork, join) independently per offload queue (`AsyncCompute` vs `Transfer`)
        // so an early Transfer readback joining at frame-end never blocks mid-frame AsyncCompute waves!
        let mut async_cur = (0usize, 0usize);
        let mut xfer_cur = (0usize, 0usize);
        let final_gfx = graphics.len().saturating_sub(1);

        for &i in &candidates {
            let q = offload_queue[i].unwrap();
            let raw_fork = earliest[i];
            let mut raw_join = latest[i];
            // External-output-only offloaded passes (e.g. `RdgQueue::Transfer` mid-frame GPU->host
            // feedback readbacks with no downstream Graphics consumer) join at the final Graphics
            // batch so the frame's completion timeline guarantees readback visibility before retire.
            if raw_join == n && graphics.len() >= 2 {
                raw_join = final_gfx;
            }
            if raw_join >= graphics.len() || raw_fork + 1 >= raw_join {
                // No overlapping graphics work between producer and consumer -> keep on Graphics.
                offload_queue[i] = None;
                changed = true;
                continue;
            }
            let (cur_fork, cur_join) = match q {
                RhiQueueKind::Transfer => &mut xfer_cur,
                _ => &mut async_cur,
            };
            // Find the previous two waves on the SAME queue for merge/monotonicity checks.
            let last_same_idx = waves.iter().rposition(|w| w.queue == q);
            let prev_same_join = last_same_idx
                .and_then(|idx| waves[..idx].iter().rposition(|w| w.queue == q))
                .map_or(0, |idx| waves[idx].join);

            if let Some(last_idx) = last_same_idx {
                let last = &mut waves[last_idx];
                let merged_fork = last.fork.max(raw_fork);
                let merged_join = last.join.min(raw_join);
                // Start a fresh AsyncCompute wave when:
                // 1) `raw_fork > last.fork` (do not delay an earlier wave's fork past graphics work), OR
                // 2) `raw_join > last.join` AND `last` contains an `Acceleration` build (TLAS/BLAS),
                //    so TLAS signals `MegaGeometryRayShadows` immediately instead of being delayed by
                //    later-joining ALU passes (e.g. `OccluderScanX`), without splitting mid-frame
                //    bandwidth-heavy compute passes into L2-contention windows over `Temporal/SpatialDirect`.
                // Keep Transfer readbacks coalesced into one batch.
                let last_has_accel = last
                    .members
                    .iter()
                    .any(|&m| matches!(systems[m].kind, GpuCommand::Acceleration(_)));
                let can_split = q == RhiQueueKind::AsyncCompute
                    && (raw_fork > last.fork || (raw_join > last.join && last_has_accel))
                    && raw_fork.max(*cur_fork) + 1 < raw_join
                    && raw_join >= *cur_join;
                if !can_split && merged_fork + 1 < merged_join && merged_join >= prev_same_join {
                    last.fork = merged_fork;
                    last.join = merged_join;
                    last.members.push(i);
                    *cur_fork = (*cur_fork).max(last.fork);
                    *cur_join = (*cur_join).max(last.join);
                    continue;
                }
            }
            // Start a new overlapping wave on queue `q`.
            let mono_fork = raw_fork.max(*cur_fork);
            if mono_fork + 1 < raw_join && raw_join >= *cur_join {
                *cur_fork = mono_fork;
                *cur_join = raw_join;
                waves.push(OffloadWave {
                    queue: q,
                    fork: mono_fork,
                    join: raw_join,
                    members: vec![i],
                });
            } else {
                offload_queue[i] = None;
                changed = true;
            }
        }
        if !changed {
            return (graphics, waves);
        }
    }
}

pub(super) fn schedule_batches(
    systems: &[GpuSystem],
    pass_images: &[RdgImageAccess],
    pass_buffers: &[RdgBufferRange],
    deps: &Dependencies,
    debug: RdgDebugConfig,
) -> (Vec<BatchPlan>, usize, usize, CrossQueueFencePlan) {
    use RhiQueueKind::{AsyncCompute, Graphics, Transfer};

    let target_queue = |s: &GpuSystem| -> Option<RhiQueueKind> {
        match s.queue {
            RdgQueue::Graphics => None,
            RdgQueue::AsyncCompute if debug.enable_async_compute => match s.kind {
                GpuCommand::Dispatch { reads_tlas, .. }
                    if !reads_tlas || debug.enable_compute_ray_query =>
                {
                    Some(AsyncCompute)
                }
                GpuCommand::Acceleration(_) if debug.enable_compute_ray_query => Some(AsyncCompute),
                GpuCommand::FillBuffer { .. } | GpuCommand::CopyBuffer { .. } => Some(AsyncCompute),
                GpuCommand::Deferred(_) => Some(AsyncCompute),
                _ => None,
            },
            RdgQueue::Transfer if debug.enable_transfer_queue => match s.kind {
                GpuCommand::FillBuffer { .. }
                | GpuCommand::CopyBuffer { .. }
                | GpuCommand::CopyImageToBuffer { .. } => Some(Transfer),
                _ => None,
            },
            _ => None,
        }
    };

    let initial: Vec<Option<RhiQueueKind>> = systems.iter().map(target_queue).collect();
    if initial.iter().all(Option::is_none) {
        return (
            vec![BatchPlan::new(Graphics, (0..systems.len()).collect())],
            0,
            0,
            CrossQueueFencePlan::default(),
        );
    }

    let (graphics, waves) = place_multi_wave(initial, systems, deps);
    if waves.is_empty() {
        return (
            vec![BatchPlan::new(Graphics, (0..systems.len()).collect())],
            0,
            0,
            CrossQueueFencePlan::default(),
        );
    }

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
    let mut wave_fork_batch: Vec<usize> = vec![0; waves.len()];
    let mut wave_join_batch: Vec<usize> = vec![0; waves.len()];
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
                wave_join_batch[wi] = gfx_batch_idx;
            }
        }

        // Check if any waves fork right after `seg_end - 1`.
        let forking_waves: Vec<usize> = waves
            .iter()
            .enumerate()
            .filter(|(_, w)| w.fork + 1 == seg_end)
            .map(|(wi, _)| wi)
            .collect();
        if !forking_waves.is_empty() {
            gfx.needs_signal = true;
        }

        batches.push(gfx);

        // Emit each forking offload wave immediately after its producer Graphics batch.
        for wi in forking_waves {
            let w = &waves[wi];
            let off_idx = batches.len();
            wave_fork_batch[wi] = gfx_batch_idx;
            wave_batch_idx[wi] = Some(off_idx);
            match w.queue {
                AsyncCompute => async_count += w.members.len(),
                Transfer => transfer_count += w.members.len(),
                Graphics => {}
            }
            let mut off = BatchPlan::new(w.queue, w.members.clone());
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

            let mut wait_stage = if w.queue == Transfer {
                StageFlags::COPY
            } else {
                StageFlags::COMPUTE_SHADER
            };
            if w.queue == AsyncCompute
                && off.pass_indices.iter().any(|&i| {
                    matches!(
                        systems[i].kind,
                        GpuCommand::FillBuffer { .. } | GpuCommand::CopyBuffer { .. }
                    )
                })
            {
                wait_stage |= StageFlags::COPY;
            }
            if w.queue == AsyncCompute
                && off
                    .pass_indices
                    .iter()
                    .any(|&i| matches!(systems[i].kind, GpuCommand::Acceleration(_)))
            {
                wait_stage |= StageFlags::ACCELERATION_STRUCTURE_BUILD;
            }
            if off.pass_indices.iter().any(|&i| {
                matches!(
                    systems[i].kind,
                    GpuCommand::Dispatch {
                        size: DispatchSize::Indirect { .. },
                        ..
                    }
                )
            }) {
                wait_stage |= StageFlags::DRAW_INDIRECT;
            }
            off.wait_batches.push((gfx_batch_idx, wait_stage));

            // If this offload wave also depends on an earlier wave on a DIFFERENT offloaded queue,
            // add explicit wait edge so 3-queue vector-clock happens-before is exact.
            for (prev_wi, prev_w) in waves[..wi].iter().enumerate() {
                if prev_w.queue == w.queue {
                    continue;
                }
                let has_dep = w.members.iter().any(|&m| {
                    deps.predecessors(m)
                        .iter()
                        .any(|p| prev_w.members.contains(p))
                });
                if has_dep && let Some(prev_off_idx) = wave_batch_idx[prev_wi] {
                    off.wait_batches.push((prev_off_idx, wait_stage));
                }
            }

            batches.push(off);
        }
    }

    let mut fence_plan = CrossQueueFencePlan {
        waves: Vec::with_capacity(waves.len()),
    };
    for (wi, w) in waves.iter().enumerate() {
        fence_plan.waves.push(CrossQueueWaveFence {
            fork_batch: wave_fork_batch[wi],
            compute_batch: wave_batch_idx[wi].unwrap(),
            join_batch: wave_join_batch[wi],
            fork_pass: graphics[w.fork],
            join_pass: graphics[w.join],
            compute_passes: w.members.len(),
            queue: w.queue,
        });
    }

    (batches, async_count, transfer_count, fence_plan)
}

fn push_epilogue_image(list: &mut Vec<EpilogueImageTransition>, entry: EpilogueImageTransition) {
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
                push_epilogue_image(
                    &mut fork.epilogue_read_images,
                    EpilogueImageTransition {
                        id: a.id,
                        base_mip: a.base_mip,
                        mip_count: a.mip_count,
                        base_layer: a.base_layer,
                        layer_count: a.layer_count,
                        target_usage: a.usage,
                    },
                );
            }
        }
        for &br in systems[i].buffer_slice(pass_buffers) {
            if br.usage.is_write() {
                written_buffers.insert(br.id);
            } else if !written_buffers.contains(&br.id) {
                read_buffers.insert(br.id);
                if !fork.epilogue_read_buffers.contains(&br.id) {
                    fork.epilogue_read_buffers.push(br.id);
                }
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
                stages |= a.usage.vk_state_for_queue(RhiQueueKind::Graphics).1;
                if !a.usage.is_write() {
                    // Only transition the exact subresource & target usage on queues that support it
                    // (Transfer-only queues cannot perform SHADER_READ_ONLY layout transitions).
                    if offload.queue != RhiQueueKind::Transfer {
                        push_epilogue_image(
                            &mut offload.epilogue_read_images,
                            EpilogueImageTransition {
                                id: a.id,
                                base_mip: a.base_mip,
                                mip_count: a.mip_count,
                                base_layer: a.base_layer,
                                layer_count: a.layer_count,
                                target_usage: a.usage,
                            },
                        );
                    }
                }
            }
        }
        for &br in systems[i].buffer_slice(pass_buffers) {
            if written_buffers.contains(&br.id)
                || (br.usage.is_write() && read_buffers.contains(&br.id))
            {
                stages |= br.usage.vk_state_for_queue(RhiQueueKind::Graphics).0;
                if !br.usage.is_write()
                    && offload.queue != RhiQueueKind::Transfer
                    && !offload.epilogue_read_buffers.contains(&br.id)
                {
                    offload.epilogue_read_buffers.push(br.id);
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
