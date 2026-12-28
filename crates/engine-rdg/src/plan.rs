//! Dependency compilation, overwrite-aware Dead-Pass Culling, multi-layer/mip subresource
//! slots, byte-range buffer hazard tracking, and physical aliasing conflict validation.
use super::batches::{BatchPlan, CrossQueueFencePlan, schedule_batches};
use super::*;
use engine_core::system_graph::{AccessHistory, Dependencies};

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

struct Slots {
    /// Prefix sum of `array_layers * mip_levels` per image.
    image_offsets: Vec<usize>,
    image_mips: Vec<usize>,
}

impl Slots {
    fn new(images: &[ImageStateTrack]) -> Self {
        let mut image_offsets = Vec::with_capacity(images.len() + 1);
        let mut image_mips = Vec::with_capacity(images.len());
        image_offsets.push(0);
        for image in images {
            let mips = image.mip_count();
            let layers = image.layer_count();
            image_mips.push(mips);
            image_offsets.push(image_offsets.last().unwrap() + mips * layers);
        }
        Self {
            image_offsets,
            image_mips,
        }
    }

    fn total_image_slots(&self) -> usize {
        *self.image_offsets.last().unwrap()
    }

    fn image(&self, id: RdgImageId) -> std::ops::Range<usize> {
        let i = id.0 as usize;
        self.image_offsets[i]..self.image_offsets[i + 1]
    }

    fn for_each_image_slot(
        &self,
        images: &[ImageStateTrack],
        a: RdgImageAccess,
        mut f: impl FnMut(usize),
    ) {
        let i = a.id.0 as usize;
        let base = self.image_offsets[i];
        let total_mips = self.image_mips[i] as u32;
        let total_layers = images[i].layer_count() as u32;
        let (mb, me) = a.resolved_mip_range(total_mips);
        let (lb, le) = a.resolved_layer_range(total_layers);
        let stride = self.image_mips[i];
        for layer in lb..le {
            let row = base + (layer as usize) * stride;
            for mip in mb..me {
                f(row + mip as usize);
            }
        }
    }

    fn buffer(&self, id: RdgBufferId) -> usize {
        self.total_image_slots() + id.0 as usize
    }
}

/// Subresource image hazard tracker supporting disjoint-pixel `ComputeStorageOverlap` waves
/// (e.g., 7 material shading bins writing disjoint pixels of `GBuf`) without false WAW edges,
/// while preserving exact RAW/WAR/WAW serialization against non-overlap accesses.
#[derive(Default)]
struct ImageSlotHistory {
    writers: Vec<usize>,
    readers: Vec<usize>,
    overlap_deps: Vec<usize>,
    in_overlap: bool,
}

impl ImageSlotHistory {
    fn access(&mut self, deps: &mut Dependencies, pass: usize, usage: RdgUsage) {
        let is_overlap = usage == RdgUsage::ComputeStorageOverlap;
        let is_write = usage.is_write();
        if is_overlap {
            if !self.in_overlap {
                self.overlap_deps.clear();
                self.overlap_deps.append(&mut self.writers);
                self.overlap_deps.append(&mut self.readers);
                self.in_overlap = true;
            }
            for &prev in &self.overlap_deps {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            if !self.writers.contains(&pass) {
                self.writers.push(pass);
            }
        } else if is_write {
            self.in_overlap = false;
            self.overlap_deps.clear();
            for prev in self.writers.drain(..) {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            for reader in self.readers.drain(..) {
                if reader != pass {
                    deps.add(reader, pass);
                }
            }
            self.writers.push(pass);
        } else {
            self.in_overlap = false;
            self.overlap_deps.clear();
            for &prev in &self.writers {
                if prev != pass {
                    deps.add(prev, pass);
                }
            }
            if !self.writers.contains(&pass) && !self.readers.contains(&pass) {
                self.readers.push(pass);
            }
        }
    }
}

/// Range-aware buffer hazard history so disjoint byte-ranges `[0..A)` and `[A..B)`
/// never create false WAW/WAR edges while still tracking exact RAW/WAW/WAR on overlaps.
/// Commutative `ComputeAtomicOverlap` writers overlap freely with each other and synchronize
/// against non-overlap readers/writers before and after.
#[derive(Default)]
struct RangedBufferHistory {
    whole: AccessHistory,
    has_partial: bool,
    has_atomic_overlap: bool,
    /// `(pass_idx, range)` used when a buffer sees partial byte-range or atomic-overlap accesses.
    records: Vec<(usize, RdgBufferRange)>,
}

impl RangedBufferHistory {
    fn access(&mut self, deps: &mut Dependencies, pass: usize, range: RdgBufferRange) {
        let is_atomic_overlap = matches!(
            range.usage,
            RdgBufferUsage::ComputeAtomicOverlap | RdgBufferUsage::GraphicsAtomicOverlap
        );
        let is_write = range.usage.is_write();
        if !self.has_partial && !self.has_atomic_overlap && !is_atomic_overlap && range.is_whole() {
            self.whole.access(deps, pass, is_write);
            self.records.push((pass, range));
            return;
        }
        if !range.is_whole() {
            self.has_partial = true;
        }
        if is_atomic_overlap {
            self.has_atomic_overlap = true;
        }
        // Pairwise check against prior overlapping accesses on this buffer (bounded per-frame list).
        for &(prev_pass, prev) in &self.records {
            if prev_pass == pass || !prev.overlaps(range) {
                continue;
            }
            let prev_atomic = matches!(
                prev.usage,
                RdgBufferUsage::ComputeAtomicOverlap | RdgBufferUsage::GraphicsAtomicOverlap
            );
            if prev_atomic && is_atomic_overlap {
                // Commutative device-scope atomics (e.g. feedback counters) do not serialize each other.
                continue;
            }
            if prev.usage.is_write() || is_write {
                deps.add(prev_pass, pass);
            }
        }
        self.records.push((pass, range));
    }
}

impl GpuSystemGraph {
    fn validate_accesses(&self) -> anyhow::Result<()> {
        use anyhow::ensure;
        for id in &self.external_outputs {
            ensure!(
                (id.0 as usize) < self.images.len(),
                "unknown external image {id:?}"
            );
        }
        for id in &self.external_buffer_outputs {
            ensure!(
                (id.0 as usize) < self.buffers.len(),
                "unknown external buffer {id:?}"
            );
        }
        for (i, image) in self.images.iter().enumerate() {
            if let Some(region) = image.alias {
                ensure!(
                    region.byte_start < region.byte_end,
                    "invalid alias for image {i} on heap {}",
                    region.heap_id
                );
            }
        }
        for (i, buffer) in self.buffers.iter().enumerate() {
            if let Some(region) = buffer.alias {
                ensure!(
                    region.byte_start < region.byte_end,
                    "invalid alias for buffer {i} on heap {}",
                    region.heap_id
                );
            }
        }
        for system in &self.passes {
            let name = system.name;
            for access in system.image_slice(&self.pass_images) {
                let Some(image) = self.images.get(access.id.0 as usize) else {
                    anyhow::bail!("{name} uses unknown image {:?}", access.id);
                };
                let mips = image.mip_count() as u32;
                let layers = image.layer_count() as u32;
                ensure!(
                    if access.mip_count == 0 {
                        access.base_mip == 0
                    } else {
                        access.base_mip < mips && access.mip_count <= mips - access.base_mip
                    },
                    "{name} uses invalid mip range {} + {} of {mips} on image {}",
                    access.base_mip,
                    access.mip_count,
                    access.id.0
                );
                ensure!(
                    if access.layer_count == 0 {
                        access.base_layer == 0
                    } else {
                        access.base_layer < layers
                            && access.layer_count <= layers - access.base_layer
                    },
                    "{name} uses invalid layer range {} + {} of {layers} on image {}",
                    access.base_layer,
                    access.layer_count,
                    access.id.0
                );
            }
            for br in system.buffer_slice(&self.pass_buffers) {
                ensure!(
                    (br.id.0 as usize) < self.buffers.len(),
                    "{name} uses unknown buffer {:?}",
                    br.id
                );
            }
            match system.kind {
                GpuCommand::Dispatch {
                    size:
                        DispatchSize::Indirect {
                            args_buffer,
                            args_offset,
                        },
                    ..
                } => {
                    ensure!(
                        args_offset.is_multiple_of(4),
                        "{name} indirect offset is not word aligned"
                    );
                    ensure!(
                        system
                            .buffer_slice(&self.pass_buffers)
                            .iter()
                            .any(|r| r.id == args_buffer
                                && matches!(
                                    r.usage,
                                    RdgBufferUsage::IndirectArgsRead
                                        | RdgBufferUsage::IndirectAndComputeRead
                                        | RdgBufferUsage::IndirectAndComputeReadWrite
                                )),
                        "{name} uses conflicting indirect arguments on {args_buffer:?}"
                    );
                }
                GpuCommand::CopyBuffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => {
                    let same_overlap = src == dst
                        && src_offset < dst_offset.saturating_add(size)
                        && dst_offset < src_offset.saturating_add(size);
                    ensure!(
                        !same_overlap && size != 0,
                        "{name} needs non-overlapping copy ranges and a non-empty copy"
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn schedule(&mut self) -> anyhow::Result<GpuPlan> {
        self.validate_accesses()?;
        let total = self.passes.len();
        let slots = Slots::new(&self.images);
        let count = slots.total_image_slots() + self.buffers.len();
        let mut live = vec![false; count];
        for &image in &self.external_outputs {
            live[slots.image(image)].fill(true);
        }
        for &buffer in &self.external_buffer_outputs {
            live[slots.buffer(buffer)] = true;
        }
        // Overwrite-aware backward Dead-Pass Culling:
        // - Partial writes keep prior producers of the subresource live.
        // - Full-overwrite writes (`full_overwrite == true` without read) satisfy liveness
        //   and truncate dead earlier overwriters!
        let mut culled = Vec::new();
        let mut systems = Vec::with_capacity(total);
        for system in self.passes.drain(..).rev() {
            let img_acc = system.image_slice(&self.pass_images);
            let buf_acc = system.buffer_slice(&self.pass_buffers);
            let writes_live_image = img_acc.iter().any(|&a| {
                if !a.usage.is_write() {
                    return false;
                }
                let mut hit = false;
                slots.for_each_image_slot(&self.images, a, |s| {
                    if live[s] {
                        hit = true;
                    }
                });
                hit
            });
            let writes_live_buffer = buf_acc
                .iter()
                .any(|br| br.usage.is_write() && live[slots.buffer(br.id)]);
            if system.pinned || writes_live_image || writes_live_buffer {
                // First clear subresources completely overwritten by this pass (before marking reads!).
                for &a in img_acc {
                    if a.full_overwrite
                        && a.usage.is_write()
                        && !matches!(
                            a.usage,
                            RdgUsage::ComputeStorageReadWrite | RdgUsage::ComputeStorageOverlap
                        )
                    {
                        slots.for_each_image_slot(&self.images, a, |s| live[s] = false);
                    }
                }
                for br in buf_acc {
                    if br.full_overwrite
                        && br.is_whole()
                        && br.usage.is_write()
                        && !matches!(
                            br.usage,
                            RdgBufferUsage::ComputeStorageReadWrite
                                | RdgBufferUsage::ComputeAtomicOverlap
                                | RdgBufferUsage::IndirectAndComputeReadWrite
                                | RdgBufferUsage::GraphicsStorageReadWrite
                                | RdgBufferUsage::GraphicsAtomicOverlap
                        )
                    {
                        live[slots.buffer(br.id)] = false;
                    }
                }
                // Then mark all reads and non-overwrite writes live for earlier producers.
                for &a in img_acc {
                    let is_pure_overwrite = a.full_overwrite
                        && a.usage.is_write()
                        && !matches!(
                            a.usage,
                            RdgUsage::ComputeStorageReadWrite | RdgUsage::ComputeStorageOverlap
                        );
                    if !is_pure_overwrite {
                        slots.for_each_image_slot(&self.images, a, |s| live[s] = true);
                    }
                }
                for br in buf_acc {
                    let is_pure_overwrite = br.full_overwrite
                        && br.is_whole()
                        && br.usage.is_write()
                        && !matches!(
                            br.usage,
                            RdgBufferUsage::ComputeStorageReadWrite
                                | RdgBufferUsage::ComputeAtomicOverlap
                                | RdgBufferUsage::IndirectAndComputeReadWrite
                                | RdgBufferUsage::GraphicsStorageReadWrite
                                | RdgBufferUsage::GraphicsAtomicOverlap
                        );
                    if !is_pure_overwrite {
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
        let mut all_image_span: Vec<Option<(usize, usize)>> = vec![None; self.images.len()];
        let mut all_buffer_span: Vec<Option<(usize, usize)>> = vec![None; self.buffers.len()];

        for (i, system) in systems.iter().enumerate() {
            match system.kind {
                GpuCommand::Acceleration(_) => acceleration.access(&mut dependencies, i, true),
                GpuCommand::Dispatch {
                    reads_tlas: true, ..
                } => acceleration.access(&mut dependencies, i, false),
                _ => {}
            }
            for &a in system.image_slice(&self.pass_images) {
                slots.for_each_image_slot(&self.images, a, |slot| {
                    image_history[slot].access(&mut dependencies, i, a.usage);
                });
                let image = a.id.0 as usize;
                all_image_span[image] = Some(match all_image_span[image] {
                    Some((f, l)) => (f.min(i), l.max(i)),
                    None => (i, i),
                });
                if self.images[image].alias.is_some() && image_users[image].last() != Some(&i) {
                    image_users[image].push(i);
                }
            }
            for &br in system.buffer_slice(&self.pass_buffers) {
                let buf = br.id.0 as usize;
                buffer_history[buf].access(&mut dependencies, i, br);
                all_buffer_span[buf] = Some(match all_buffer_span[buf] {
                    Some((f, l)) => (f.min(i), l.max(i)),
                    None => (i, i),
                });
                if self.buffers[buf].alias.is_some() && buffer_users[buf].last() != Some(&i) {
                    buffer_users[buf].push(i);
                }
            }
        }

        // Physical aliasing conflict validation & dependency insertion for BOTH Images and Buffers!
        validate_and_link_aliases(
            "image",
            &image_users,
            |idx| self.images[idx].alias,
            |idx| self.external_outputs.contains(&RdgImageId(idx as u32)),
            &systems,
            &mut dependencies,
            self.debug.enable_async_compute || self.debug.enable_transfer_queue,
        )?;
        validate_and_link_aliases(
            "buffer",
            &buffer_users,
            |idx| self.buffers[idx].alias,
            |idx| {
                self.external_buffer_outputs
                    .contains(&RdgBufferId(idx as u32))
            },
            &systems,
            &mut dependencies,
            self.debug.enable_async_compute || self.debug.enable_transfer_queue,
        )?;

        let (batches, async_count, transfer_count, cross_queue_fences) = schedule_batches(
            &systems,
            &self.pass_images,
            &self.pass_buffers,
            &dependencies,
            self.debug,
        );

        // Compute observed Pass-level lifetimes (with dual-pipe AsyncCompute widening) for
        // feeding back into Pass-granularity `TransientTargetPool` & `TransientBufferPool`!
        let mut pass_queue = vec![RhiQueueKind::Graphics; systems.len()];
        for b in &batches {
            for &p in &b.pass_indices {
                pass_queue[p] = b.queue;
            }
        }
        // Map each compiled pass index `p` to an invariant logical ordinal anchored by its
        // `RenderSystemGraph` group order (`group_ordinal * 256 + local_in_group`), preventing
        // variable prefix pass counts (e.g., RayScene wind BLAS builds) from shifting downstream
        // transient buffer intervals across frames!
        let mut logical_ord = Vec::with_capacity(systems.len());
        if self.group_ordinals.is_empty() {
            logical_ord.extend(0..systems.len());
        } else {
            let mut per_group_counts: HashMap<&'static str, usize> = HashMap::new();
            let fallback_base = self.group_ordinals.len();
            for (p, sys) in systems.iter().enumerate() {
                let g_ord = self
                    .group_ordinals
                    .get(sys.group)
                    .copied()
                    .unwrap_or(fallback_base + p);
                let sub = per_group_counts.entry(sys.group).or_insert(0);
                let ord = g_ord * 256 + (*sub).min(255);
                *sub += 1;
                logical_ord.push(ord);
            }
        }
        let to_ord = |p: usize| logical_ord.get(p).copied().unwrap_or(p);

        let mut observed = ObservedPassLifetimes::default();
        for (idx, span) in all_image_span.into_iter().enumerate() {
            let (Some((f, l)), Some(label)) = (span, self.images[idx].label) else {
                continue;
            };
            let ext = self.external_outputs.contains(&RdgImageId(idx as u32));
            let (of, ol) = (to_ord(f), to_ord(l));
            let mut iv = TransientInterval::new(of, ol, ext);
            for (p, sys) in systems[f..=l].iter().enumerate() {
                if pass_queue[f + p] != RhiQueueKind::Graphics
                    && sys
                        .image_slice(&self.pass_images)
                        .iter()
                        .any(|a| a.id.0 as usize == idx)
                {
                    iv = iv.with_async_range(of, ol);
                    break;
                }
            }
            // Widen async_range to the enclosing Fork..Join pass ordinals for any cross-queue wave touching this image.
            if iv.touches_async_compute() {
                for wave in &cross_queue_fences.waves {
                    if wave.fork_pass <= l && wave.join_pass >= f {
                        iv = iv.with_async_range(to_ord(wave.fork_pass), to_ord(wave.join_pass));
                    }
                }
            }
            observed.image_intervals.insert(label, iv);
        }
        for (idx, span) in all_buffer_span.into_iter().enumerate() {
            let (Some((f, l)), Some(label)) = (span, self.buffers[idx].label) else {
                continue;
            };
            let ext = self
                .external_buffer_outputs
                .contains(&RdgBufferId(idx as u32));
            let (of, ol) = (to_ord(f), to_ord(l));
            let mut iv = TransientInterval::new(of, ol, ext);
            for (p, sys) in systems[f..=l].iter().enumerate() {
                if pass_queue[f + p] != RhiQueueKind::Graphics
                    && sys
                        .buffer_slice(&self.pass_buffers)
                        .iter()
                        .any(|br| br.id.0 as usize == idx)
                {
                    iv = iv.with_async_range(of, ol);
                    break;
                }
            }
            if iv.touches_async_compute() {
                for wave in &cross_queue_fences.waves {
                    if wave.fork_pass <= l && wave.join_pass >= f {
                        iv = iv.with_async_range(to_ord(wave.fork_pass), to_ord(wave.join_pass));
                    }
                }
            }
            observed.buffer_intervals.insert(label, iv);
        }

        Ok(GpuPlan {
            total,
            systems,
            culled,
            dependencies,
            batches,
            async_count,
            transfer_count,
            cross_queue_fences,
            observed_lifetimes: observed,
        })
    }
}

fn validate_and_link_aliases(
    kind: &str,
    users: &[Vec<usize>],
    alias_of: impl Fn(usize) -> Option<RdgAliasRegion>,
    is_external: impl Fn(usize) -> bool,
    systems: &[GpuSystem],
    dependencies: &mut Dependencies,
    multi_queue: bool,
) -> anyhow::Result<()> {
    for (i, a) in users.iter().enumerate().filter(|(_, u)| !u.is_empty()) {
        let region = alias_of(i).unwrap();
        for (j, b) in users
            .iter()
            .enumerate()
            .skip(i + 1)
            .filter(|(_, u)| !u.is_empty())
        {
            if !region.overlaps(alias_of(j).unwrap()) {
                continue;
            }
            let (first, second) = if a[0] < b[0] { (a, b) } else { (b, a) };
            let end = *first.last().unwrap();
            let first_id = if a[0] < b[0] { i } else { j };
            anyhow::ensure!(
                end < second[0] && !is_external(first_id),
                "overlapping live {kind}s {i} and {j} in transient heap {} between {} and {}",
                region.heap_id,
                systems[end].name,
                systems[second[0]].name
            );
            dependencies.add(end, second[0]);
            if multi_queue {
                for &from in first {
                    for &to in second {
                        if systems[from].queue != RdgQueue::Graphics
                            || systems[to].queue != RdgQueue::Graphics
                        {
                            dependencies.add(from, to);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
