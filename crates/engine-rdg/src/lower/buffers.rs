//! Automatic byte-range buffer barrier emission, Read->Read cache-scope elision,
//! UAV atomic overlap, physical transient buffer aliasing handoff, and `ClobberResources` poison.

use super::alias::{AliasOccupant, claim, handoff_barrier};
use super::{PassLowerCtx, PassOutput};
use crate::*;

#[derive(Clone, Copy)]
struct BufferAccessState {
    usage: RdgBufferUsage,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
}

pub(super) fn lower_buffer_accesses(
    buffers: &mut [BufferStateTrack],
    accesses: &[RdgBufferRange],
    ctx: PassLowerCtx,
    alias_occupants: &mut Vec<AliasOccupant<RdgBufferId>>,
    out: &mut PassOutput<'_>,
) {
    for &br in accesses {
        let (dst_stage, dst_access) = br.usage.rhi_state_for_queue(ctx.queue);
        let state = BufferAccessState {
            usage: br.usage,
            dst_stage,
            dst_access,
        };
        let btrack = &mut buffers[br.id.0 as usize];

        handle_buffer_alias_and_clobber(btrack, br.id, state, ctx, alias_occupants, out);

        if !br.is_whole() || !btrack.subranges.is_empty() {
            lower_subrange_buffer_access(btrack, br, state, ctx.queue, out);
        } else {
            lower_whole_buffer_access(btrack, state, ctx.queue, out);
        }
    }
}

fn handle_buffer_alias_and_clobber(
    btrack: &mut BufferStateTrack,
    bid: RdgBufferId,
    state: BufferAccessState,
    ctx: PassLowerCtx,
    alias_occupants: &mut Vec<AliasOccupant<RdgBufferId>>,
    out: &mut PassOutput<'_>,
) {
    let Some(reg) = btrack.alias else {
        return;
    };
    let can_clobber = ctx.debug.clobber_resources && state.usage.is_write();
    let mut clobber_this_buffer = false;
    let mut pending_clobber_alias_mem = None;

    // First-class Transient Buffer Heap Aliasing Handoff:
    if let Some((prev_stage, prev_access)) = claim(
        alias_occupants,
        bid,
        reg,
        ctx.queue,
        state.dst_stage,
        state.dst_access,
        StageFlags::NONE,
    ) {
        let alias_mem = handoff_barrier(
            prev_stage,
            prev_access,
            state.dst_stage,
            state.dst_access,
            can_clobber.then_some(StageFlags::TRANSFER),
        );
        if can_clobber {
            pending_clobber_alias_mem = Some(alias_mem);
            clobber_this_buffer = true;
        } else {
            out.barriers.memory_barriers.push(alias_mem);
        }
        out.metrics.generated_aliasing_barriers += 1;
        btrack.whole = BufferSubrangeTrack::whole_default();
        btrack.subranges.clear();
    } else if can_clobber && !btrack.whole.ever_written {
        clobber_this_buffer = true;
    }

    if !clobber_this_buffer {
        return;
    }
    let mut clob_bar = BarrierPlan::default();
    if let Some(mem) = pending_clobber_alias_mem {
        clob_bar.memory_barriers.push(mem);
    }
    out.clobbers.push(CompiledPassSubmit::FillBuffer {
        name: "RdgClobberBuffer",
        barriers: clob_bar,
        buffer: btrack.handle,
        offset: 0,
        size: WHOLE_SIZE,
        // Quiet NaN (f32::NAN bit pattern) catches uninitialized reads immediately.
        value: 0x7FC0_0000,
    });
    out.metrics.clobber_passes_injected += 1;
    btrack.whole.stage = StageFlags::TRANSFER;
    btrack.whole.access = AccessFlags::TRANSFER_WRITE;
    btrack.whole.ever_written = true;
    btrack.whole.last_was_write = true;
    btrack.whole.accessed = true;
    btrack.whole.last_queue = ctx.queue;
    btrack.whole.visible_stages = StageFlags::NONE;
    btrack.whole.visible_accesses = AccessFlags::NONE;
}

fn lower_subrange_buffer_access(
    btrack: &mut BufferStateTrack,
    br: RdgBufferRange,
    state: BufferAccessState,
    queue: RhiQueueKind,
    out: &mut PassOutput<'_>,
) {
    if btrack.subranges.is_empty() && btrack.whole.accessed {
        btrack.subranges.push(btrack.whole);
    }
    let is_write = state.usage.is_write();
    let is_atomic_overlap = state.usage.is_atomic_overlap();
    let mut need_stage = StageFlags::NONE;
    let mut need_access = AccessFlags::NONE;
    let mut needs_bar = false;
    let mut any_overlap = false;
    let mut exact = None;
    let mut stage = state.dst_stage;
    let mut access = state.dst_access;

    for (index, sub) in btrack.subranges.iter().enumerate() {
        let replaces_range = sub.offset == br.offset && sub.size == br.size;
        if replaces_range {
            exact = Some(index);
        }
        if !sub.overlaps(br) {
            continue;
        }
        any_overlap = true;
        if sub.last_queue != queue {
            continue;
        }
        let already_visible = !sub.ever_written
            || (sub.visible_stages.contains(state.dst_stage)
                && sub.visible_accesses.contains(state.dst_access));
        if (!sub.last_was_write && !is_write && already_visible)
            || (sub.last_was_atomic_overlap && is_atomic_overlap)
        {
            // No barrier orders these accesses. If replacing this track or
            // collapsing the entire list, the next hazard must wait on both.
            if replaces_range || br.is_whole() {
                stage |= sub.stage;
                access |= sub.access;
            }
            continue;
        }
        if sub.accessed || sub.ever_written {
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
        out.barriers.buffer_barriers.push(BufferBarrierDesc {
            buffer: btrack.handle,
            offset: br.offset,
            size: br.size,
            src_stage: need_stage,
            src_access: need_access,
            dst_stage: state.dst_stage,
            dst_access: state.dst_access,
        });
        out.metrics.generated_buffer_barriers += 1;
    } else if any_overlap && !is_write {
        out.metrics.merged_read_barriers_saved += 1;
    }

    let updated = BufferSubrangeTrack {
        offset: br.offset,
        size: br.size,
        stage,
        access,
        visible_stages: if is_write {
            StageFlags::NONE
        } else {
            state.dst_stage
        },
        visible_accesses: if is_write {
            AccessFlags::NONE
        } else {
            state.dst_access
        },
        ever_written: is_write || btrack.whole.ever_written,
        last_was_write: is_write,
        last_was_atomic_overlap: is_atomic_overlap,
        accessed: true,
        last_queue: queue,
    };
    if br.is_whole() {
        btrack.subranges.clear();
        btrack.whole = updated;
    } else {
        if let Some(index) = exact {
            btrack.subranges[index] = updated;
        } else {
            btrack.subranges.push(updated);
        }
        if is_write {
            btrack.whole.ever_written = true;
        }
    }
}

fn lower_whole_buffer_access(
    btrack: &mut BufferStateTrack,
    state: BufferAccessState,
    queue: RhiQueueKind,
    out: &mut PassOutput<'_>,
) {
    let is_write = state.usage.is_write();
    let w = &mut btrack.whole;
    let same_queue = w.last_queue == queue;
    let already_visible = !w.ever_written
        || !same_queue
        || (w.visible_stages.contains(state.dst_stage)
            && w.visible_accesses.contains(state.dst_access));

    if !w.last_was_write && !is_write && already_visible {
        if w.accessed {
            out.metrics.merged_read_barriers_saved += 1;
        }
        if same_queue && w.accessed {
            w.stage |= state.dst_stage;
            w.access |= state.dst_access;
        } else {
            w.stage = state.dst_stage;
            w.access = state.dst_access;
        }
        w.visible_stages |= state.dst_stage;
        w.visible_accesses |= state.dst_access;
        w.accessed = true;
        w.last_queue = queue;
        return;
    }

    let is_atomic_overlap = state.usage.is_atomic_overlap();
    if same_queue && w.last_was_atomic_overlap && is_atomic_overlap {
        w.stage |= state.dst_stage;
        w.access |= state.dst_access;
        w.accessed = true;
        return;
    }

    if same_queue && (w.accessed || w.ever_written) {
        out.barriers.buffer_barriers.push(BufferBarrierDesc {
            buffer: btrack.handle,
            offset: 0,
            size: WHOLE_SIZE,
            src_stage: w.stage,
            src_access: if w.last_was_write {
                w.access
            } else {
                AccessFlags::NONE
            },
            dst_stage: state.dst_stage,
            dst_access: state.dst_access,
        });
        out.metrics.generated_buffer_barriers += 1;
    }

    if is_write {
        w.stage = state.dst_stage;
        w.access = state.dst_access;
        w.ever_written = true;
        w.visible_stages = StageFlags::NONE;
        w.visible_accesses = AccessFlags::NONE;
    } else {
        if !w.last_was_write && same_queue && w.accessed {
            w.stage |= state.dst_stage;
            w.access |= state.dst_access;
        } else {
            w.stage = state.dst_stage;
            w.access = state.dst_access;
        }
        w.visible_stages |= state.dst_stage;
        w.visible_accesses |= state.dst_access;
    }
    w.last_was_write = is_write;
    w.last_was_atomic_overlap = is_atomic_overlap;
    w.accessed = true;
    w.last_queue = queue;
}
