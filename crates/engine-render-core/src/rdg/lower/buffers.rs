//! Automatic byte-range buffer barrier emission, Read->Read cache-scope elision,
//! UAV atomic overlap, physical transient buffer aliasing handoff, and `ClobberResources` poison.

use super::LowerMetrics;
use crate::rdg::*;

/// Last users of an interval of transient linear buffer memory.
#[derive(Clone, Copy)]
pub(super) struct AliasBufferOccupant {
    buf_id: RdgBufferId,
    region: RdgAliasRegion,
    stage: StageFlags,
    access: AccessFlags,
    queue: RhiQueueKind,
}

fn release_buffer_region(users: &mut Vec<AliasBufferOccupant>, claimed: RdgAliasRegion) {
    for index in (0..users.len()).rev() {
        if !users[index].region.overlaps(claimed) {
            continue;
        }
        let old = users.swap_remove(index);
        if old.region.byte_start < claimed.byte_start {
            let mut left = old;
            left.region.byte_end = claimed.byte_start;
            users.push(left);
        }
        if old.region.byte_end > claimed.byte_end {
            let mut right = old;
            right.region.byte_start = claimed.byte_end;
            users.push(right);
        }
    }
}

fn ranges_overlap(
    a_off: DeviceSize,
    a_sz: DeviceSize,
    b_off: DeviceSize,
    b_sz: DeviceSize,
) -> bool {
    if a_sz == 0 || b_sz == 0 {
        return false;
    }
    let a_end = if a_sz == WHOLE_SIZE {
        u64::MAX
    } else {
        a_off.saturating_add(a_sz)
    };
    let b_end = if b_sz == WHOLE_SIZE {
        u64::MAX
    } else {
        b_off.saturating_add(b_sz)
    };
    a_off < b_end && b_off < a_end
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_buffer_accesses(
    buffers: &mut [BufferStateTrack],
    accesses: &[RdgBufferRange],
    queue: RhiQueueKind,
    b_idx: usize,
    local_pos: usize,
    clobber_resources: bool,
    alias_occupants: &mut Vec<AliasBufferOccupant>,
    barriers: &mut BarrierPlan,
    clobbers: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    for &br in accesses {
        let bid = br.id;
        let usage = br.usage;
        let (dst_stage, dst_access) = usage.vk_state_for_queue(queue);
        let btrack = &mut buffers[bid.0 as usize];
        let mut clobber_this_buffer = false;
        let mut pending_clobber_alias_mem: Option<MemoryBarrierDesc> = None;

        // First-class Transient Buffer Heap Aliasing Handoff:
        if let Some(reg) = btrack.alias {
            let mut prev_stage = StageFlags::NONE;
            let mut prev_access = AccessFlags::NONE;
            let mut need_alias_mem = false;
            for occ in alias_occupants.iter() {
                if occ.buf_id != bid && occ.region.overlaps(reg) {
                    if occ.queue == queue {
                        prev_stage |= occ.stage;
                        prev_access |= occ.access;
                    }
                    need_alias_mem = true;
                }
            }
            if need_alias_mem {
                let will_clobber = clobber_resources && usage.is_write();
                let alias_mem = MemoryBarrierDesc {
                    src_stage: if prev_stage == StageFlags::NONE {
                        StageFlags::TOP_OF_PIPE
                    } else {
                        prev_stage
                    },
                    src_access: prev_access,
                    dst_stage: if will_clobber {
                        StageFlags::TRANSFER
                    } else {
                        dst_stage
                    },
                    dst_access: if will_clobber {
                        AccessFlags::TRANSFER_WRITE | AccessFlags::MEMORY_READ
                    } else {
                        dst_access | AccessFlags::MEMORY_READ
                    },
                };
                if will_clobber {
                    pending_clobber_alias_mem = Some(alias_mem);
                    clobber_this_buffer = true;
                } else {
                    barriers.memory_barriers.push(alias_mem);
                }
                metrics.generated_aliasing_barriers += 1;
                btrack.whole = GpuSystemGraph::default_buffer_subrange();
                btrack.subranges.clear();
                release_buffer_region(alias_occupants, reg);
            } else if clobber_resources && usage.is_write() && !btrack.whole.ever_written {
                clobber_this_buffer = true;
            }
            if let Some(existing) = alias_occupants
                .iter_mut()
                .find(|occ| occ.buf_id == bid && occ.queue == queue)
            {
                existing.stage |= dst_stage;
                existing.access |= dst_access;
            } else {
                alias_occupants.push(AliasBufferOccupant {
                    buf_id: bid,
                    region: reg,
                    stage: dst_stage,
                    access: dst_access,
                    queue,
                });
            }
        }

        if clobber_this_buffer {
            let mut clob_bar = BarrierPlan::default();
            if let Some(mem) = pending_clobber_alias_mem {
                clob_bar.memory_barriers.push(mem);
            }
            clobbers.push(CompiledPassSubmit::FillBuffer {
                name: "RdgClobberBuffer",
                barriers: clob_bar,
                buffer: btrack.handle,
                offset: 0,
                size: WHOLE_SIZE,
                // Quiet NaN (f32::NAN bit pattern) catches uninitialized reads immediately!
                value: 0x7FC0_0000,
            });
            metrics.clobber_passes_injected += 1;
            btrack.whole.stage = StageFlags::TRANSFER;
            btrack.whole.access = AccessFlags::TRANSFER_WRITE;
            btrack.whole.ever_written = true;
            btrack.whole.last_was_write = true;
            btrack.whole.last_batch_idx = Some(b_idx);
            btrack.whole.last_queue = queue;
            btrack.whole.visible_stages = StageFlags::NONE;
            btrack.whole.visible_accesses = AccessFlags::NONE;
        }

        // Subrange fast-path vs disjoint byte-range tracking:
        let use_subrange = !br.is_whole() || !btrack.subranges.is_empty();
        if use_subrange {
            if btrack.subranges.is_empty() && btrack.whole.last_batch_idx.is_some() {
                btrack.subranges.push(btrack.whole);
            }
            let is_atomic_overlap = matches!(
                usage,
                RdgBufferUsage::ComputeAtomicOverlap | RdgBufferUsage::GraphicsAtomicOverlap
            );
            let mut need_stage = StageFlags::NONE;
            let mut need_access = AccessFlags::NONE;
            let mut needs_bar = false;
            let mut any_overlap = false;
            for sub in &btrack.subranges {
                if !ranges_overlap(sub.offset, sub.size, br.offset, br.size) {
                    continue;
                }
                any_overlap = true;
                let same_queue = sub.last_queue == queue;
                if !same_queue {
                    continue;
                }
                let already_visible = !sub.ever_written
                    || (sub.visible_stages.contains(dst_stage)
                        && sub.visible_accesses.contains(dst_access));
                if !sub.last_was_write && !usage.is_write() && already_visible {
                    continue;
                }
                if sub.last_was_atomic_overlap && is_atomic_overlap && sub.stage == dst_stage {
                    continue;
                }
                if sub.last_batch_idx.is_some() || sub.ever_written {
                    needs_bar = true;
                    need_stage |= sub.stage;
                    if sub.last_was_write {
                        need_access |= sub.access;
                    }
                }
            }
            if !any_overlap && btrack.whole.ever_written && btrack.whole.last_queue == queue {
                needs_bar = true;
                need_stage |= btrack.whole.stage;
                if btrack.whole.last_was_write {
                    need_access |= btrack.whole.access;
                }
            }
            if needs_bar {
                barriers.buffer_barriers.push(BufferBarrierDesc {
                    buffer: btrack.handle,
                    offset: br.offset,
                    size: br.size,
                    src_stage: need_stage,
                    src_access: need_access,
                    dst_stage,
                    dst_access,
                });
                metrics.generated_buffer_barriers += 1;
            } else if any_overlap && !usage.is_write() {
                metrics.merged_read_barriers_saved += 1;
            }
            let updated = BufferSubrangeTrack {
                offset: br.offset,
                size: br.size,
                stage: dst_stage,
                access: dst_access,
                visible_stages: if usage.is_write() {
                    StageFlags::NONE
                } else {
                    dst_stage
                },
                visible_accesses: if usage.is_write() {
                    AccessFlags::NONE
                } else {
                    dst_access
                },
                ever_written: usage.is_write() || btrack.whole.ever_written,
                last_was_write: usage.is_write(),
                last_was_atomic_overlap: is_atomic_overlap,
                last_pass_in_batch: Some(local_pos),
                last_batch_idx: Some(b_idx),
                last_queue: queue,
            };
            if br.is_whole() {
                btrack.subranges.clear();
                btrack.whole = updated;
            } else {
                if let Some(existing) = btrack
                    .subranges
                    .iter_mut()
                    .find(|s| s.offset == br.offset && s.size == br.size)
                {
                    *existing = updated;
                } else {
                    btrack.subranges.push(updated);
                }
                if usage.is_write() {
                    btrack.whole.ever_written = true;
                }
            }
            continue;
        }

        // Fast path: whole-buffer access with no prior partial subranges.
        let w = &mut btrack.whole;
        let same_queue = w.last_queue == queue;
        let already_visible = !w.ever_written
            || !same_queue
            || (w.visible_stages.contains(dst_stage) && w.visible_accesses.contains(dst_access));

        if !w.last_was_write && !usage.is_write() && already_visible {
            if w.last_batch_idx.is_some() {
                metrics.merged_read_barriers_saved += 1;
            }
            if same_queue && w.last_batch_idx.is_some() {
                w.stage |= dst_stage;
                w.access |= dst_access;
            } else {
                w.stage = dst_stage;
                w.access = dst_access;
            }
            w.visible_stages |= dst_stage;
            w.visible_accesses |= dst_access;
            w.last_pass_in_batch = Some(local_pos);
            w.last_batch_idx = Some(b_idx);
            w.last_queue = queue;
            continue;
        }

        let is_atomic_overlap = matches!(
            usage,
            RdgBufferUsage::ComputeAtomicOverlap | RdgBufferUsage::GraphicsAtomicOverlap
        );
        if same_queue && w.last_was_atomic_overlap && is_atomic_overlap && w.stage == dst_stage {
            w.stage |= dst_stage;
            w.access |= dst_access;
            w.last_pass_in_batch = Some(local_pos);
            w.last_batch_idx = Some(b_idx);
            w.last_queue = queue;
            continue;
        }

        let needs_bar = same_queue && (w.last_batch_idx.is_some() || w.ever_written);
        if needs_bar {
            barriers.buffer_barriers.push(BufferBarrierDesc {
                buffer: btrack.handle,
                offset: 0,
                size: WHOLE_SIZE,
                src_stage: w.stage,
                src_access: if w.last_was_write {
                    w.access
                } else {
                    AccessFlags::NONE
                },
                dst_stage,
                dst_access,
            });
            metrics.generated_buffer_barriers += 1;
        }

        if usage.is_write() {
            w.stage = dst_stage;
            w.access = dst_access;
            w.ever_written = true;
            w.visible_stages = StageFlags::NONE;
            w.visible_accesses = AccessFlags::NONE;
        } else {
            if !w.last_was_write && same_queue && w.last_batch_idx.is_some() {
                w.stage |= dst_stage;
                w.access |= dst_access;
            } else {
                w.stage = dst_stage;
                w.access = dst_access;
            }
            w.visible_stages |= dst_stage;
            w.visible_accesses |= dst_access;
        }
        w.last_was_write = usage.is_write();
        w.last_was_atomic_overlap = is_atomic_overlap;
        w.last_pass_in_batch = Some(local_pos);
        w.last_batch_idx = Some(b_idx);
        w.last_queue = queue;
    }
}
