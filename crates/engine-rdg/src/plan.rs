//! Dependency compilation, overwrite-aware Dead-Pass Culling, multi-layer/mip subresource
//! slots, byte-range buffer hazard tracking, and physical aliasing conflict validation.

mod hazards;
mod validate;

use super::batches::{BatchPlan, CrossQueueFencePlan, CrossQueueWaveFence, schedule_batches};
use super::*;
use engine_core::system_graph::{AccessHistory, Dependencies};
use hazards::{ImageSlotHistory, RangedBufferHistory};
use validate::{AliasEdge, validate_and_link_aliases};

pub(super) struct GpuPlan {
    pub total: usize,
    pub systems: Vec<GpuSystem>,
    pub culled: Vec<GpuSystem>,
    pub dependencies: Dependencies,
    pub batches: Vec<BatchPlan>,
    pub async_count: usize,
    pub transfer_count: usize,
    pub cross_queue_fences: CrossQueueFencePlan,
    pub observed_lifetimes: ObservedPassLifetimes,
}

struct HazardAnalysis {
    image_aliases: Vec<AliasEdge>,
    buffer_aliases: Vec<AliasEdge>,
    dependencies: Dependencies,
    image_spans: Vec<PassSpan>,
    buffer_spans: Vec<PassSpan>,
}

#[derive(Clone, Copy, Default)]
struct PassSpan {
    declared: Option<(usize, usize)>,
    offload: Option<(usize, usize)>,
}

impl PassSpan {
    fn record(&mut self, pass: usize) {
        self.declared.get_or_insert((pass, pass)).1 = pass;
    }

    fn include_wave(&mut self, fork: usize, join: usize) {
        let (first, last) = self.offload.get_or_insert((fork, join));
        *first = (*first).min(fork);
        *last = (*last).max(join);
    }

    fn interval(
        self,
        external: bool,
        waves: &[CrossQueueWaveFence],
        ordinals: &[usize],
    ) -> Option<TransientInterval> {
        let (first, last) = self.declared?;
        let mut iv = TransientInterval::new(ordinals[first], ordinals[last], external);
        if let Some((fork, join)) = self.offload {
            iv = iv
                .with_async_range(iv.first_use, iv.last_use)
                .with_async_range(fork, join);
            // Preserve the conservative envelope of all windows intersecting the declared span.
            for wave in waves {
                if wave.fork_pass <= last && wave.join_pass >= first {
                    iv = iv.with_async_range(ordinals[wave.fork_pass], ordinals[wave.join_pass]);
                }
            }
        }
        Some(iv)
    }
}

impl GpuSystemGraph {
    pub(super) fn schedule(&mut self) -> anyhow::Result<GpuPlan> {
        self.validate_accesses()?;
        let total = self.passes.len();
        let (systems, culled) = self.cull_dead_passes();
        let hazards = self.analyze_hazards(&systems)?;

        let (mut batches, async_count, transfer_count, cross_queue_fences) = schedule_batches(
            &systems,
            &self.pass_images,
            &self.pass_buffers,
            &hazards.dependencies,
            self.debug,
        );
        self.extend_alias_waits(&systems, &hazards, &mut batches);
        let observed_lifetimes = self.collect_observed_lifetimes(
            &systems,
            &batches,
            &cross_queue_fences.waves,
            hazards.image_spans,
            hazards.buffer_spans,
        );

        Ok(GpuPlan {
            total,
            systems,
            culled,
            dependencies: hazards.dependencies,
            batches,
            async_count,
            transfer_count,
            cross_queue_fences,
            observed_lifetimes,
        })
    }

    /// Overwrite-aware backward Dead-Pass Culling:
    /// - Partial writes keep prior producers of the subresource live.
    /// - Pure full-overwrite writes satisfy liveness and truncate dead earlier overwriters.
    fn cull_dead_passes(&mut self) -> (Vec<GpuSystem>, Vec<GpuSystem>) {
        let total = self.passes.len();
        let image_slots = self.image_subresources.len();
        let mut live = vec![false; image_slots + self.buffers.len() + total];
        let (live_images, rest) = live.split_at_mut(image_slots);
        let (live_buffers, keep) = rest.split_at_mut(self.buffers.len());
        for &image in &self.external_outputs {
            live_images[self.images[image.0 as usize].sub_range()].fill(true);
        }
        for &buffer in &self.external_buffer_outputs {
            live_buffers[buffer.0 as usize] = true;
        }
        let mut count = 0;
        for (system, needed) in self.passes.iter().zip(keep.iter_mut()).rev() {
            let img_acc = system.image_slice(&self.pass_images);
            let buf_acc = system.buffer_slice(&self.pass_buffers);
            *needed = system.pinned
                || img_acc.iter().any(|&a| {
                    a.usage.is_write()
                        && self.images[a.id.0 as usize]
                            .access_slots(a)
                            .any(|s| live_images[s])
                })
                || buf_acc
                    .iter()
                    .any(|br| br.usage.is_write() && live_buffers[br.id.0 as usize]);
            if *needed {
                count += 1;
                // First clear subresources completely overwritten by this pass (before marking reads!).
                for &a in img_acc {
                    if a.is_pure_overwrite() {
                        for s in self.images[a.id.0 as usize].access_slots(a) {
                            live_images[s] = false;
                        }
                    }
                }
                for br in buf_acc {
                    if br.is_pure_overwrite() {
                        live_buffers[br.id.0 as usize] = false;
                    }
                }
                // Then mark all reads and non-overwrite writes live for earlier producers.
                for &a in img_acc {
                    if !a.is_pure_overwrite() {
                        for s in self.images[a.id.0 as usize].access_slots(a) {
                            live_images[s] = true;
                        }
                    }
                }
                for br in buf_acc {
                    if !br.is_pure_overwrite() {
                        live_buffers[br.id.0 as usize] = true;
                    }
                }
            }
        }
        // Preserve both declaration orders, including disabled nodes in captures.
        // The common all-live path moves the command payloads once as a single block.
        let mut systems = Vec::with_capacity(count);
        let mut culled = Vec::new();
        if count == total {
            systems.append(&mut self.passes);
        } else {
            for (system, &needed) in self.passes.drain(..).zip(keep.iter()) {
                if needed {
                    systems.push(system);
                } else if self.capture.is_some() {
                    culled.push(system);
                }
            }
        }
        (systems, culled)
    }

    fn analyze_hazards(&self, systems: &[GpuSystem]) -> anyhow::Result<HazardAnalysis> {
        let mut dependencies = Dependencies::new(systems.len());
        let mut image_history: Vec<ImageSlotHistory> = (0..self.image_subresources.len())
            .map(|_| ImageSlotHistory::default())
            .collect();
        let mut buffer_history =
            RangedBufferHistory::for_graph(self.buffers.len(), &self.pass_buffers);
        let mut acceleration = AccessHistory::default();
        let mut image_users = vec![Vec::new(); self.images.len()];
        let mut buffer_users = vec![Vec::new(); self.buffers.len()];
        let mut image_spans = vec![PassSpan::default(); self.images.len()];
        let mut buffer_spans = vec![PassSpan::default(); self.buffers.len()];

        for (i, system) in systems.iter().enumerate() {
            match system.kind {
                GpuCommand::Acceleration(_) => acceleration.access(&mut dependencies, i, true),
                GpuCommand::Dispatch {
                    reads_tlas: true, ..
                } => acceleration.access(&mut dependencies, i, false),
                _ => {}
            }
            for &a in system.image_slice(&self.pass_images) {
                let image = a.id.0 as usize;
                for slot in self.images[image].access_slots(a) {
                    image_history[slot].access(&mut dependencies, i, a.usage);
                }
                image_spans[image].record(i);
                if self.images[image].alias.is_some() && image_users[image].last() != Some(&i) {
                    image_users[image].push(i);
                }
            }
            for br in system.buffer_slice(&self.pass_buffers) {
                let buf = br.id.0 as usize;
                buffer_history[buf].access(&mut dependencies, i, br);
                buffer_spans[buf].record(i);
                if self.buffers[buf].alias.is_some() && buffer_users[buf].last() != Some(&i) {
                    buffer_users[buf].push(i);
                }
            }
        }

        // Physical aliasing conflict validation & dependency insertion for BOTH Images and Buffers.
        let multi_queue = self.debug.enable_async_compute || self.debug.enable_transfer_queue;
        let image_aliases = validate_and_link_aliases(
            "image",
            &image_users,
            |idx| self.images[idx].alias,
            |idx| self.external_outputs.contains(&RdgImageId(idx as u32)),
            systems,
            &mut dependencies,
            multi_queue,
        )?;
        let buffer_aliases = validate_and_link_aliases(
            "buffer",
            &buffer_users,
            |idx| self.buffers[idx].alias,
            |idx| {
                self.external_buffer_outputs
                    .contains(&RdgBufferId(idx as u32))
            },
            systems,
            &mut dependencies,
            multi_queue,
        )?;

        Ok(HazardAnalysis {
            image_aliases,
            buffer_aliases,
            dependencies,
            image_spans,
            buffer_spans,
        })
    }

    /// Logical-ID handoffs cannot see a physical successor under another ID.
    /// Extend only the existing wait that orders this particular queue pair.
    fn extend_alias_waits(
        &self,
        systems: &[GpuSystem],
        hazards: &HazardAnalysis,
        batches: &mut [BatchPlan],
    ) {
        use RhiQueueKind::Graphics;
        if batches.len() <= 1
            || (hazards.image_aliases.is_empty() && hazards.buffer_aliases.is_empty())
        {
            return;
        }
        let mut owner = vec![0; systems.len()];
        // A Graphics consumer may be several submits *after* its producer joined.
        let mut join = vec![None; batches.len()];
        for (index, batch) in batches.iter().enumerate() {
            for &pass in &batch.pass_indices {
                owner[pass] = index;
            }
            if batch.queue == Graphics {
                for (slot, &(source, _)) in batch.wait_batches.iter().enumerate() {
                    join[source] = Some((index, slot));
                }
            }
        }
        for (edges, image) in [
            (&hazards.image_aliases, true),
            (&hazards.buffer_aliases, false),
        ] {
            for edge in edges {
                let (src, dst) = (owner[edge.from], owner[edge.to]);
                let (from_queue, to_queue) = (batches[src].queue, batches[dst].queue);
                if from_queue == to_queue {
                    continue;
                }
                let (batch, slot) = if to_queue == Graphics {
                    join[src].expect("each offload joins Graphics")
                } else {
                    // Graphics may feed a later fork. Between two offload queues
                    // the compiler emits a direct wait on the source wave.
                    let slot = batches[dst]
                        .wait_batches
                        .iter()
                        .position(|&(source, _)| {
                            if from_queue == Graphics {
                                batches[source].queue == Graphics
                            } else {
                                source == src
                            }
                        })
                        .expect("alias dependency crosses a queue wait");
                    (dst, slot)
                };
                let wait = &mut batches[batch].wait_batches[slot].1;
                if wait.contains(StageFlags::ALL_COMMANDS) {
                    continue;
                }
                if image {
                    for access in systems[edge.to].image_slice(&self.pass_images) {
                        if access.id.0 as usize == edge.target {
                            *wait |= access.usage.rhi_state_for_queue(to_queue).1;
                            if self.debug.clobber_resources
                                && access.usage.is_write()
                                && self.images[edge.target].res.aspect == ImageAspect::COLOR
                                && to_queue != RhiQueueKind::Transfer
                            {
                                *wait |= StageFlags::ALL_TRANSFER;
                            }
                        }
                    }
                    continue;
                }
                for access in systems[edge.to].buffer_slice(&self.pass_buffers) {
                    if access.id.0 as usize == edge.target {
                        *wait |= access.usage.rhi_state_for_queue(to_queue).0;
                        if self.debug.clobber_resources && access.usage.is_write() {
                            *wait |= StageFlags::TRANSFER;
                        }
                    }
                }
            }
        }
    }

    /// Compute observed Pass-level lifetimes (with group-anchored logical ordinals and
    /// dual-pipe AsyncCompute widening) for feeding back into Pass-granularity transient pools.
    fn collect_observed_lifetimes(
        &self,
        systems: &[GpuSystem],
        batches: &[BatchPlan],
        waves: &[CrossQueueWaveFence],
        mut image_spans: Vec<PassSpan>,
        mut buffer_spans: Vec<PassSpan>,
    ) -> ObservedPassLifetimes {
        let ordinals = self.compute_logical_ordinals(systems);
        // An external readback declared after the last Graphics pass can be hoisted into
        // a much earlier wave. Visit its actual batch once, independent of declaration order.
        for wave in waves {
            let fork = ordinals[wave.fork_pass];
            let join = ordinals[wave.join_pass];
            for &p in &batches[wave.offload_batch].pass_indices {
                for access in systems[p].image_slice(&self.pass_images) {
                    image_spans[access.id.0 as usize].include_wave(fork, join);
                }
                for access in systems[p].buffer_slice(&self.pass_buffers) {
                    buffer_spans[access.id.0 as usize].include_wave(fork, join);
                }
            }
        }

        let mut observed = ObservedPassLifetimes::default();
        for (idx, span) in image_spans.into_iter().enumerate() {
            let Some(label) = self.images[idx].label else {
                continue;
            };
            let ext = self.external_outputs.contains(&RdgImageId(idx as u32));
            if let Some(iv) = span.interval(ext, waves, &ordinals) {
                observed.image_intervals.insert(label, iv);
            }
        }
        for (idx, span) in buffer_spans.into_iter().enumerate() {
            let Some(label) = self.buffers[idx].label else {
                continue;
            };
            let ext = self
                .external_buffer_outputs
                .contains(&RdgBufferId(idx as u32));
            if let Some(iv) = span.interval(ext, waves, &ordinals) {
                observed.buffer_intervals.insert(label, iv);
            }
        }
        observed
    }

    /// Map each compiled pass index `p` to an invariant logical ordinal anchored by its
    /// `RenderSystemGraph` group order (`group_ordinal * 256 + local_in_group`), preventing
    /// variable prefix pass counts (e.g., RayScene wind BLAS builds) from shifting downstream
    /// transient buffer intervals across frames.
    fn compute_logical_ordinals(&self, systems: &[GpuSystem]) -> Vec<usize> {
        if self.group_ordinals.is_empty() {
            return (0..systems.len()).collect();
        }
        let mut logical_ord = Vec::with_capacity(systems.len());
        let mut per_group_counts: HashMap<&'static str, usize> = HashMap::new();
        let fallback_base = self.group_ordinals.len();
        for (p, sys) in systems.iter().enumerate() {
            let g_ord = self
                .group_ordinals
                .get(sys.group)
                .copied()
                .unwrap_or(fallback_base + p);
            let sub = per_group_counts.entry(sys.group).or_insert(0);
            logical_ord.push(g_ord * 256 + (*sub).min(255));
            *sub += 1;
        }
        logical_ord
    }
}
