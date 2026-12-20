//! Automatic buffer barrier emission, Read->Read cache-scope elision, and UAV atomic overlap.

use super::LowerMetrics;
use crate::rdg::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_buffer_accesses(
    buffers: &mut [BufferStateTrack],
    accesses: &[(RdgBufferId, RdgBufferUsage)],
    queue: RhiQueueKind,
    b_idx: usize,
    local_pos: usize,
    barriers: &mut BarrierPlan,
    metrics: &mut LowerMetrics,
) {
    for &(bid, usage) in accesses {
        let btrack = &mut buffers[bid.0 as usize];
        let (dst_stage, dst_access) = usage.vk_state_for_queue(queue);
        let same_queue = btrack.last_queue == queue;
        let already_visible = !btrack.ever_written
            || !same_queue
            || (btrack.visible_stages.contains(dst_stage)
                && btrack.visible_accesses.contains(dst_access));

        if !btrack.last_was_write && !usage.is_write() && already_visible {
            // Read->Read with already-visible stage/access scope (or static buffer): ZERO barrier!
            if btrack.last_batch_idx.is_some() {
                metrics.merged_read_barriers_saved += 1;
            }
            if same_queue && btrack.last_batch_idx.is_some() {
                btrack.stage |= dst_stage;
                btrack.access |= dst_access;
            } else {
                btrack.stage = dst_stage;
                btrack.access = dst_access;
            }
            btrack.visible_stages |= dst_stage;
            btrack.visible_accesses |= dst_access;
            btrack.last_pass_in_batch = Some(local_pos);
            btrack.last_batch_idx = Some(b_idx);
            btrack.last_queue = queue;
            continue;
        }

        // UE 5.7 `BeginUAVOverlap`: consecutive `ComputeAtomicOverlap` passes on the same queue
        // (e.g. `ClusterSoftRast || BrickSoftRast` atomic `InterlockedMax` on `vis64_buf`, or
        // disjoint depth-bucket blocks) overlap concurrently on GPU SMs with ZERO WAW barrier!
        let is_atomic_overlap = usage == RdgBufferUsage::ComputeAtomicOverlap;
        if same_queue && btrack.last_was_atomic_overlap && is_atomic_overlap {
            btrack.stage |= dst_stage;
            btrack.access |= dst_access;
            btrack.last_pass_in_batch = Some(local_pos);
            btrack.last_batch_idx = Some(b_idx);
            btrack.last_queue = queue;
            continue;
        }

        // Same-queue hazard (RAW, WAW, WAR, or new reader stage/access scope needing visibility!)
        // Cross-queue hazard is already synchronized by the Fork/Join Timeline Semaphore.
        let needs_bar = same_queue && (btrack.last_batch_idx.is_some() || btrack.ever_written);
        if needs_bar {
            let desc = BufferBarrierDesc {
                buffer: btrack.handle,
                offset: 0,
                size: WHOLE_SIZE,
                src_stage: btrack.stage,
                src_access: if btrack.last_was_write {
                    btrack.access
                } else {
                    AccessFlags::NONE
                },
                dst_stage,
                dst_access,
            };
            // Batch SSBO buffer barriers directly into each pass's single `vkCmdPipelineBarrier2`
            // (per NVIDIA Vulkan Best Practices: reserve GPU-only `VkEvent` Split Barriers for
            // heavy RenderTarget/Image layout+ROP transitions so SSBOs don't emit dozens of events!).
            barriers.buffer_barriers.push(desc);
            metrics.generated_buffer_barriers += 1;
        }

        if usage.is_write() {
            btrack.stage = dst_stage;
            btrack.access = dst_access;
            btrack.ever_written = true;
            btrack.visible_stages = StageFlags::NONE;
            btrack.visible_accesses = AccessFlags::NONE;
        } else {
            if !btrack.last_was_write && same_queue && btrack.last_batch_idx.is_some() {
                btrack.stage |= dst_stage;
                btrack.access |= dst_access;
            } else {
                btrack.stage = dst_stage;
                btrack.access = dst_access;
            }
            btrack.visible_stages |= dst_stage;
            btrack.visible_accesses |= dst_access;
        }
        btrack.last_was_write = usage.is_write();
        btrack.last_was_atomic_overlap = is_atomic_overlap;
        btrack.last_pass_in_batch = Some(local_pos);
        btrack.last_batch_idx = Some(b_idx);
        btrack.last_queue = queue;
    }
}
