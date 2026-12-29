//! Post-batch cross-queue epilogue transitions (images + dirty buffer subranges before
//! Fork/Join signal) and frame-end external output final layout transitions.

use super::LowerMetrics;
use crate::batches::BatchPlan;
use crate::*;

#[derive(Clone, Copy)]
struct ImageTransitionTarget {
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
    dst_layout: ImageLayout,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
}

#[derive(Clone, Copy)]
enum EpilogueMode {
    CrossQueue {
        queue: RhiQueueKind,
        batch_idx: usize,
    },
    ExternalFinal {
        batch_idx: usize,
    },
}

impl EpilogueMode {
    fn in_scope(self, sub: &SubresourceTrack) -> bool {
        match self {
            Self::CrossQueue { queue, .. } => {
                sub.last_queue == queue && sub.last_batch_idx.is_some()
            }
            Self::ExternalFinal { batch_idx } => sub.last_batch_idx == Some(batch_idx),
        }
    }

    fn needs_transition(self, sub: &SubresourceTrack, dst_layout: ImageLayout) -> bool {
        match self {
            Self::CrossQueue { .. } => sub.layout != dst_layout || sub.last_was_write,
            Self::ExternalFinal { batch_idx } => {
                sub.layout != dst_layout
                    || (sub.last_was_write && sub.last_batch_idx == Some(batch_idx))
            }
        }
    }

    fn update_subresource(self, sub: &mut SubresourceTrack, target: ImageTransitionTarget) {
        sub.layout = target.dst_layout;
        sub.stage = target.dst_stage;
        sub.access = target.dst_access;
        sub.last_was_write = false;
        sub.last_was_overlap = false;
        if let Self::CrossQueue { queue, batch_idx } = self {
            sub.visible_stages = target.dst_stage;
            sub.visible_accesses = target.dst_access;
            sub.last_batch_idx = Some(batch_idx);
            sub.last_queue = queue;
        }
    }
}

/// Unified uniform-vs-per-subresource image transition helper shared by cross-queue epilogues (5E)
/// and frame-end external output final transitions (5F).
fn transition_image_epilogue_range(
    img: &ImageStateTrack,
    subresources: &mut [SubresourceTrack],
    target: ImageTransitionTarget,
    mode: EpilogueMode,
    barriers: &mut BarrierPlan,
    generated_image_barriers: &mut usize,
) {
    let img_handle = img.res.image;
    let aspect = img.res.aspect;
    let total_mips = img.mip_count() as u32;
    let total_layers = img.layer_count() as u32;
    let (mb, me) = if target.mip_count == 0 {
        (0, total_mips)
    } else {
        (
            target.base_mip,
            (target.base_mip + target.mip_count).min(total_mips),
        )
    };
    let (lb, le) = if target.layer_count == 0 {
        (0, total_layers)
    } else {
        (
            target.base_layer,
            (target.base_layer + target.layer_count).min(total_layers),
        )
    };
    let full = mb == 0 && me == total_mips && lb == 0 && le == total_layers;
    let make_barrier = |sub: &SubresourceTrack, bm: u32, mc: u32, bl: u32, lc: u32| {
        let same_scope = mode.in_scope(sub);
        let src_stage = if same_scope {
            sub.stage
        } else {
            StageFlags::TOP_OF_PIPE
        };
        let src_access = if same_scope && sub.last_was_write {
            sub.access
        } else {
            AccessFlags::NONE
        };
        ImageBarrierDesc {
            image: img_handle,
            aspect,
            base_mip: bm,
            mip_count: mc,
            base_layer: bl,
            layer_count: lc,
            src_stage,
            src_access,
            dst_stage: target.dst_stage,
            dst_access: target.dst_access,
            old_layout: sub.layout,
            new_layout: target.dst_layout,
        }
    };
    if full && img.is_uniform(subresources) {
        let sub0 = img.sub_slice(subresources)[0];
        if mode.needs_transition(&sub0, target.dst_layout) {
            barriers.image_barriers.push(make_barrier(
                &sub0,
                0,
                REMAINING_MIP_LEVELS,
                0,
                REMAINING_ARRAY_LAYERS,
            ));
            *generated_image_barriers += 1;
            for sub in img.sub_slice_mut(subresources) {
                mode.update_subresource(sub, target);
            }
        }
    } else {
        for l in lb..le {
            for m in mb..me {
                let sidx = img.sub_index(l, m);
                let sub = &mut subresources[sidx];
                if mode.needs_transition(sub, target.dst_layout) {
                    barriers.image_barriers.push(make_barrier(sub, m, 1, l, 1));
                    *generated_image_barriers += 1;
                    mode.update_subresource(sub, target);
                }
            }
        }
    }
}

fn flush_dirty_buffer_track(
    handle: BufferHandle,
    track: &mut BufferSubrangeTrack,
    queue: RhiQueueKind,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
    barriers: &mut BarrierPlan,
    generated_buffer_barriers: &mut usize,
) {
    if track.last_was_write && track.last_queue == queue {
        barriers.buffer_barriers.push(BufferBarrierDesc {
            buffer: handle,
            offset: track.offset,
            size: track.size,
            src_stage: track.stage,
            src_access: track.access,
            dst_stage,
            dst_access,
        });
        *generated_buffer_barriers += 1;
        track.stage = dst_stage;
        track.access = dst_access;
        track.visible_stages = dst_stage;
        track.visible_accesses = dst_access;
        track.last_was_write = false;
        track.last_was_atomic_overlap = false;
        track.accessed = true;
        track.last_queue = queue;
    }
}

/// 5E. Per-Subresource / Per-Usage Cross-Queue Epilogue Transitions (before Fork/Join Signal).
pub(super) fn emit_cross_queue_epilogue(
    images: &[ImageStateTrack],
    subresources: &mut [SubresourceTrack],
    buffers: &mut [BufferStateTrack],
    bplan: &BatchPlan,
    b_idx: usize,
    batch_passes: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    if bplan.epilogue_read_images.is_empty() && bplan.epilogue_read_buffers.is_empty() {
        return;
    }
    let queue = bplan.queue;
    let mode = EpilogueMode::CrossQueue {
        queue,
        batch_idx: b_idx,
    };
    let mut epi_bar = BarrierPlan::default();
    for tr in &bplan.epilogue_read_images {
        let img = &images[tr.id.0 as usize];
        let (dst_layout, dst_stage, dst_access) = tr.target_usage.rhi_state_for_queue(queue);
        transition_image_epilogue_range(
            img,
            subresources,
            ImageTransitionTarget {
                base_mip: tr.base_mip,
                mip_count: tr.mip_count,
                base_layer: tr.base_layer,
                layer_count: tr.layer_count,
                dst_layout,
                dst_stage,
                dst_access,
            },
            mode,
            &mut epi_bar,
            &mut metrics.generated_image_barriers,
        );
    }
    let (epi_buf_stage, epi_buf_access) =
        RdgBufferUsage::AllShaderStorageRead.rhi_state_for_queue(queue);
    for &bid in &bplan.epilogue_read_buffers {
        let btrack = &mut buffers[bid.0 as usize];
        if !btrack.subranges.is_empty() {
            for sr in &mut btrack.subranges {
                flush_dirty_buffer_track(
                    btrack.handle,
                    sr,
                    queue,
                    epi_buf_stage,
                    epi_buf_access,
                    &mut epi_bar,
                    &mut metrics.generated_buffer_barriers,
                );
            }
            if btrack.whole.last_was_write && btrack.whole.last_queue == queue {
                btrack.whole.last_was_write = false;
            }
        } else {
            debug_assert!(btrack.whole.offset == 0 && btrack.whole.size == WHOLE_SIZE);
            flush_dirty_buffer_track(
                btrack.handle,
                &mut btrack.whole,
                queue,
                epi_buf_stage,
                epi_buf_access,
                &mut epi_bar,
                &mut metrics.generated_buffer_barriers,
            );
        }
    }
    if !epi_bar.is_empty() {
        batch_passes.push(CompiledPassSubmit::BarrierOnly {
            name: "RdgCrossQueueEpilogueTransition",
            barriers: epi_bar,
        });
    }
}

/// 5F. Frame-End External Output Final Transitions (on the last Graphics batch).
pub(super) fn emit_external_final_transitions(
    images: &[ImageStateTrack],
    subresources: &mut [SubresourceTrack],
    external_final_usages: &[(RdgImageId, RdgUsage)],
    b_idx: usize,
    batch_passes: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    if external_final_usages.is_empty() {
        return;
    }
    let mode = EpilogueMode::ExternalFinal { batch_idx: b_idx };
    let mut final_bar = BarrierPlan::default();
    for &(img_id, final_usage) in external_final_usages {
        let img = &images[img_id.0 as usize];
        let (dst_layout, dst_stage, dst_access) =
            final_usage.rhi_state_for_queue(RhiQueueKind::Graphics);
        transition_image_epilogue_range(
            img,
            subresources,
            ImageTransitionTarget {
                base_mip: 0,
                mip_count: 0,
                base_layer: 0,
                layer_count: 0,
                dst_layout,
                dst_stage,
                dst_access,
            },
            mode,
            &mut final_bar,
            &mut metrics.generated_image_barriers,
        );
    }
    if !final_bar.is_empty() {
        batch_passes.push(CompiledPassSubmit::BarrierOnly {
            name: "RdgExternalOutputsFinalTransition",
            barriers: final_bar,
        });
    }
}
