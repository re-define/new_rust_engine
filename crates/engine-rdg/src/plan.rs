//! Dependency compilation, overwrite-aware Dead-Pass Culling, multi-layer/mip subresource
//! slots, byte-range buffer hazard tracking, and physical aliasing conflict validation.

mod hazards;
mod validate;

use super::batches::{BatchPlan, CrossQueueFencePlan, CrossQueueWaveFence, schedule_batches};
use super::*;
use engine_core::system_graph::{AccessHistory, Dependencies};
use hazards::{ImageSlotHistory, RangedBufferHistory, Slots};
use validate::validate_and_link_aliases;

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
    dependencies: Dependencies,
    image_spans: Vec<Option<(usize, usize)>>,
    buffer_spans: Vec<Option<(usize, usize)>>,
}

impl GpuSystemGraph {
    pub(super) fn schedule(&mut self) -> anyhow::Result<GpuPlan> {
        self.validate_accesses()?;
        let total = self.passes.len();
        let slots = Slots::new(&self.images);
        let (systems, culled) = self.cull_dead_passes(&slots);
        let hazards = self.analyze_hazards(&systems, &slots)?;

        let (batches, async_count, transfer_count, cross_queue_fences) = schedule_batches(
            &systems,
            &self.pass_images,
            &self.pass_buffers,
            &hazards.dependencies,
            self.debug,
        );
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
    fn cull_dead_passes(&mut self, slots: &Slots) -> (Vec<GpuSystem>, Vec<GpuSystem>) {
        let total = self.passes.len();
        let count = slots.total_image_slots() + self.buffers.len();
        let mut live = vec![false; count];
        for &image in &self.external_outputs {
            live[slots.image(image)].fill(true);
        }
        for &buffer in &self.external_buffer_outputs {
            live[slots.buffer(buffer)] = true;
        }
        let mut culled = Vec::new();
        let mut systems = Vec::with_capacity(total);
        for system in self.passes.drain(..).rev() {
            let img_acc = system.image_slice(&self.pass_images);
            let buf_acc = system.buffer_slice(&self.pass_buffers);
            let writes_live_image = img_acc.iter().any(|&a| {
                a.usage.is_write() && slots.image_slots(&self.images, a).any(|s| live[s])
            });
            let writes_live_buffer = buf_acc
                .iter()
                .any(|br| br.usage.is_write() && live[slots.buffer(br.id)]);
            if system.pinned || writes_live_image || writes_live_buffer {
                // First clear subresources completely overwritten by this pass (before marking reads!).
                for &a in img_acc {
                    if a.is_pure_overwrite() {
                        for s in slots.image_slots(&self.images, a) {
                            live[s] = false;
                        }
                    }
                }
                for br in buf_acc {
                    if br.is_pure_overwrite() {
                        live[slots.buffer(br.id)] = false;
                    }
                }
                // Then mark all reads and non-overwrite writes live for earlier producers.
                for &a in img_acc {
                    if !a.is_pure_overwrite() {
                        for s in slots.image_slots(&self.images, a) {
                            live[s] = true;
                        }
                    }
                }
                for br in buf_acc {
                    if !br.is_pure_overwrite() {
                        live[slots.buffer(br.id)] = true;
                    }
                }
                systems.push(system);
            } else if self.capture.is_some() {
                culled.push(system);
            }
        }
        systems.reverse();
        culled.reverse();
        (systems, culled)
    }

    fn analyze_hazards(
        &self,
        systems: &[GpuSystem],
        slots: &Slots,
    ) -> anyhow::Result<HazardAnalysis> {
        let mut dependencies = Dependencies::new(systems.len());
        let mut image_history: Vec<ImageSlotHistory> = (0..slots.total_image_slots())
            .map(|_| ImageSlotHistory::default())
            .collect();
        let mut buffer_history: Vec<RangedBufferHistory> = (0..self.buffers.len())
            .map(|_| RangedBufferHistory::default())
            .collect();
        let mut acceleration = AccessHistory::default();
        let mut image_users = vec![Vec::new(); self.images.len()];
        let mut buffer_users = vec![Vec::new(); self.buffers.len()];
        let mut image_spans: Vec<Option<(usize, usize)>> = vec![None; self.images.len()];
        let mut buffer_spans: Vec<Option<(usize, usize)>> = vec![None; self.buffers.len()];

        for (i, system) in systems.iter().enumerate() {
            match system.kind {
                GpuCommand::Acceleration(_) => acceleration.access(&mut dependencies, i, true),
                GpuCommand::Dispatch {
                    reads_tlas: true, ..
                } => acceleration.access(&mut dependencies, i, false),
                _ => {}
            }
            for &a in system.image_slice(&self.pass_images) {
                for slot in slots.image_slots(&self.images, a) {
                    image_history[slot].access(&mut dependencies, i, a.usage);
                }
                let image = a.id.0 as usize;
                record_span(&mut image_spans[image], i);
                if self.images[image].alias.is_some() && image_users[image].last() != Some(&i) {
                    image_users[image].push(i);
                }
            }
            for &br in system.buffer_slice(&self.pass_buffers) {
                let buf = br.id.0 as usize;
                buffer_history[buf].access(&mut dependencies, i, br);
                record_span(&mut buffer_spans[buf], i);
                if self.buffers[buf].alias.is_some() && buffer_users[buf].last() != Some(&i) {
                    buffer_users[buf].push(i);
                }
            }
        }

        // Physical aliasing conflict validation & dependency insertion for BOTH Images and Buffers.
        let multi_queue = self.debug.enable_async_compute || self.debug.enable_transfer_queue;
        validate_and_link_aliases(
            "image",
            &image_users,
            |idx| self.images[idx].alias,
            |idx| self.external_outputs.contains(&RdgImageId(idx as u32)),
            systems,
            &mut dependencies,
            multi_queue,
        )?;
        validate_and_link_aliases(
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
            dependencies,
            image_spans,
            buffer_spans,
        })
    }

    /// Compute observed Pass-level lifetimes (with group-anchored logical ordinals and
    /// dual-pipe AsyncCompute widening) for feeding back into Pass-granularity transient pools.
    fn collect_observed_lifetimes(
        &self,
        systems: &[GpuSystem],
        batches: &[BatchPlan],
        waves: &[CrossQueueWaveFence],
        image_spans: Vec<Option<(usize, usize)>>,
        buffer_spans: Vec<Option<(usize, usize)>>,
    ) -> ObservedPassLifetimes {
        let mut pass_queue = vec![RhiQueueKind::Graphics; systems.len()];
        for b in batches {
            for &p in &b.pass_indices {
                pass_queue[p] = b.queue;
            }
        }
        let logical_ord = self.compute_logical_ordinals(systems);
        let to_ord = |p: usize| logical_ord.get(p).copied().unwrap_or(p);

        let mut observed = ObservedPassLifetimes::default();
        for (idx, span) in image_spans.into_iter().enumerate() {
            let (Some((f, l)), Some(label)) = (span, self.images[idx].label) else {
                continue;
            };
            let ext = self.external_outputs.contains(&RdgImageId(idx as u32));
            let touches_offload = systems[f..=l].iter().enumerate().any(|(p, sys)| {
                pass_queue[f + p] != RhiQueueKind::Graphics
                    && sys
                        .image_slice(&self.pass_images)
                        .iter()
                        .any(|a| a.id.0 as usize == idx)
            });
            observed.image_intervals.insert(
                label,
                observed_interval(f, l, ext, touches_offload, waves, to_ord),
            );
        }
        for (idx, span) in buffer_spans.into_iter().enumerate() {
            let (Some((f, l)), Some(label)) = (span, self.buffers[idx].label) else {
                continue;
            };
            let ext = self
                .external_buffer_outputs
                .contains(&RdgBufferId(idx as u32));
            let touches_offload = systems[f..=l].iter().enumerate().any(|(p, sys)| {
                pass_queue[f + p] != RhiQueueKind::Graphics
                    && sys
                        .buffer_slice(&self.pass_buffers)
                        .iter()
                        .any(|br| br.id.0 as usize == idx)
            });
            observed.buffer_intervals.insert(
                label,
                observed_interval(f, l, ext, touches_offload, waves, to_ord),
            );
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

#[inline]
fn record_span(span: &mut Option<(usize, usize)>, pass: usize) {
    *span = Some(match *span {
        Some((first, last)) => (first.min(pass), last.max(pass)),
        None => (pass, pass),
    });
}

fn observed_interval(
    f: usize,
    l: usize,
    external: bool,
    touches_offload: bool,
    waves: &[CrossQueueWaveFence],
    to_ord: impl Fn(usize) -> usize,
) -> TransientInterval {
    let (of, ol) = (to_ord(f), to_ord(l));
    let mut iv = TransientInterval::new(of, ol, external);
    if touches_offload {
        iv = iv.with_async_range(of, ol);
        // Widen async_range to the enclosing Fork..Join pass ordinals for any cross-queue wave touching this resource.
        for wave in waves {
            if wave.fork_pass <= l && wave.join_pass >= f {
                iv = iv.with_async_range(to_ord(wave.fork_pass), to_ord(wave.join_pass));
            }
        }
    }
    iv
}
