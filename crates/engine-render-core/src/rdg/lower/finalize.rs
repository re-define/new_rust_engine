//! Command lowering, split-event splicing, RenderPass merging, and epilogue transitions.

use super::LowerMetrics;
use super::images::SplitEvents;
use crate::rdg::batches::BatchPlan;
use crate::rdg::*;

pub(super) fn lower_command(
    images: &[ImageStateTrack],
    buffers: &[BufferStateTrack],
    pass: GpuSystem,
    barriers: BarrierPlan,
) -> CompiledPassSubmit {
    match pass.kind {
        GpuCommand::External(dispatch) => CompiledPassSubmit::External {
            name: pass.name,
            barriers,
            dispatch,
            images: pass
                .image_accesses
                .iter()
                .map(|a| {
                    let image = images[a.id.0 as usize].res;
                    (image.image, image.view, a.usage.is_write())
                })
                .collect(),
        },
        GpuCommand::Acceleration(build) => CompiledPassSubmit::Acceleration {
            name: pass.name,
            barriers,
            build,
        },
        GpuCommand::GraphicsSecondary {
            rendering,
            secondary_cmds,
        } => CompiledPassSubmit::GraphicsSecondary {
            name: pass.name.into(),
            barriers,
            rendering,
            secondary_cmds,
        },
        GpuCommand::Dispatch {
            pipeline,
            push_constants,
            size: DispatchSize::Groups(groups),
            ..
        } => CompiledPassSubmit::ComputeDispatch {
            name: pass.name,
            barriers,
            pipeline,
            push_constants,
            groups,
        },
        GpuCommand::Dispatch {
            pipeline,
            push_constants,
            size:
                DispatchSize::Indirect {
                    args_buffer,
                    args_offset,
                },
            ..
        } => CompiledPassSubmit::ComputeDispatchIndirect {
            name: pass.name,
            barriers,
            pipeline,
            push_constants,
            args_buffer: buffers[args_buffer.0 as usize].handle,
            args_offset,
        },
        GpuCommand::CopyImageToBuffer {
            src_image,
            dst_buffer,
        } => {
            let info = images[src_image.0 as usize].res;
            CompiledPassSubmit::CopyImageToBuffer {
                name: pass.name,
                barriers,
                src_image: info.image,
                src_layout: ImageLayout::TransferSrcOptimal,
                dst_buffer: buffers[dst_buffer.0 as usize].handle,
                extent: info.extent,
            }
        }
        GpuCommand::FillBuffer { buffer, value } => CompiledPassSubmit::FillBuffer {
            name: pass.name,
            barriers,
            buffer: buffers[buffer.0 as usize].handle,
            value,
        },
        GpuCommand::CopyBuffer { src, dst, size } => CompiledPassSubmit::CopyBuffer {
            name: pass.name,
            barriers,
            src: buffers[src.0 as usize].handle,
            dst: buffers[dst.0 as usize].handle,
            size,
        },
    }
}

/// Splice Split Barrier `SetSplitEvent`/`WaitSplitEvent` passes and merge consecutive
/// compatible `GraphicsSecondary` passes (`MergeRenderPasses`).
pub(super) fn splice_and_merge_passes(
    queue: RhiQueueKind,
    local_compiled: Vec<CompiledPassSubmit>,
    splits: &mut SplitEvents,
    metrics: &mut LowerMetrics,
) -> Vec<CompiledPassSubmit> {
    let mut batch_passes: Vec<CompiledPassSubmit> =
        Vec::with_capacity(local_compiled.len() + (splits.next_event_idx as usize) * 2);
    for (local_pos, pass_cmd) in local_compiled.into_iter().enumerate() {
        for (ev, sp) in std::mem::take(&mut splits.prologue_waits[local_pos]) {
            batch_passes.push(CompiledPassSubmit::WaitSplitEvent {
                name: "RdgSplitBarrierWait",
                event_idx: ev,
                barriers: sp,
            });
        }

        // Automatic UE 5.7 `MergeRenderPasses`: merge consecutive compatible `GraphicsSecondary`
        // passes when there are zero barriers between them and attachments match with `LOAD`!
        let merged = if queue == RhiQueueKind::Graphics
            && let CompiledPassSubmit::GraphicsSecondary {
                name: ref cur_name,
                barriers: ref cur_bar,
                rendering: ref cur_ren,
                secondary_cmds: ref cur_cmds,
                ..
            } = pass_cmd
            && cur_bar.is_empty()
            && let Some(CompiledPassSubmit::GraphicsSecondary {
                name: prev_name,
                rendering: prev_ren,
                secondary_cmds: prev_cmds,
                ..
            }) = batch_passes.last_mut()
            && can_merge_dynamic_rendering(prev_ren, cur_ren)
        {
            for (dst_att, src_att) in prev_ren
                .color_attachments
                .iter_mut()
                .zip(&cur_ren.color_attachments)
            {
                dst_att.store_op = src_att.store_op;
            }
            if let (Some(dst_dep), Some(src_dep)) =
                (prev_ren.depth_attachment.as_mut(), cur_ren.depth_attachment)
            {
                dst_dep.store_op = src_dep.store_op;
            }
            prev_name.to_mut().push_str(" + ");
            prev_name.to_mut().push_str(cur_name);
            prev_cmds.extend_from_slice(cur_cmds);
            metrics.merged_render_passes += 1;
            true
        } else {
            false
        };
        if !merged {
            batch_passes.push(pass_cmd);
        }

        for (ev, sp) in std::mem::take(&mut splits.epilogue_sets[local_pos]) {
            batch_passes.push(CompiledPassSubmit::SetSplitEvent {
                name: "RdgSplitBarrierSet",
                event_idx: ev,
                barriers: sp,
            });
        }
    }
    batch_passes
}

/// Unified uniform-vs-per-mip image transition helper shared by cross-queue epilogues (5E)
/// and frame-end external output final transitions (5F).
#[allow(clippy::too_many_arguments)]
fn transition_image_epilogue(
    img: &mut ImageStateTrack,
    dst_layout: ImageLayout,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
    barriers: &mut BarrierPlan,
    generated_image_barriers: &mut usize,
    in_scope: impl Fn(&SubresourceTrack) -> bool,
    needs: impl Fn(&SubresourceTrack) -> bool,
    update: impl Fn(&mut SubresourceTrack),
) {
    let img_handle = img.res.image;
    let aspect = img.res.aspect;
    let uniform = img.mips[1..].iter().all(|s| *s == img.mips[0]);
    let make_barrier = |sub: &SubresourceTrack, base_mip: u32, mip_count: u32| {
        let same_scope = in_scope(sub);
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
            base_mip,
            mip_count,
            base_layer: 0,
            layer_count: REMAINING_ARRAY_LAYERS,
            src_stage,
            src_access,
            dst_stage,
            dst_access,
            old_layout: sub.layout,
            new_layout: dst_layout,
        }
    };
    if uniform {
        let sub0 = img.mips[0];
        if needs(&sub0) {
            barriers
                .image_barriers
                .push(make_barrier(&sub0, 0, REMAINING_MIP_LEVELS));
            *generated_image_barriers += 1;
            for sub in &mut img.mips {
                update(sub);
            }
        }
    } else {
        for (m, sub) in img.mips.iter_mut().enumerate() {
            if needs(sub) {
                barriers.image_barriers.push(make_barrier(sub, m as u32, 1));
                *generated_image_barriers += 1;
                update(sub);
            }
        }
    }
}

/// 5E. Cross-Queue Epilogue Transitions (before Fork/Join Timeline Signal!)
/// Ensures images/buffers read on the opposite queue (or concurrently on BOTH queues) are
/// ALREADY transitioned & cache-visible before signaling the timeline semaphore!
pub(super) fn emit_cross_queue_epilogue(
    images: &mut [ImageStateTrack],
    buffers: &mut [BufferStateTrack],
    bplan: &BatchPlan,
    b_idx: usize,
    queue: RhiQueueKind,
    batch_passes: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    if bplan.epilogue_read_images.is_empty() && bplan.epilogue_read_buffers.is_empty() {
        return;
    }
    let mut epi_bar = BarrierPlan::default();
    let (_, epi_img_stage, epi_img_access) = RdgUsage::ShaderSampledRead.vk_state_for_queue(queue);
    for &img_id in &bplan.epilogue_read_images {
        let img = &mut images[img_id.0 as usize];
        transition_image_epilogue(
            img,
            ImageLayout::ShaderReadOnlyOptimal,
            epi_img_stage,
            epi_img_access,
            &mut epi_bar,
            &mut metrics.generated_image_barriers,
            |sub| sub.last_queue == queue && sub.last_batch_idx.is_some(),
            |sub| sub.layout != ImageLayout::ShaderReadOnlyOptimal || sub.last_was_write,
            |sub| {
                sub.layout = ImageLayout::ShaderReadOnlyOptimal;
                sub.stage = epi_img_stage;
                sub.access = epi_img_access;
                sub.visible_stages = epi_img_stage;
                sub.visible_accesses = epi_img_access;
                sub.last_was_write = false;
                sub.last_batch_idx = Some(b_idx);
                sub.last_queue = queue;
            },
        );
    }
    let (epi_buf_stage, epi_buf_access) =
        RdgBufferUsage::AllShaderStorageRead.vk_state_for_queue(queue);
    for &bid in &bplan.epilogue_read_buffers {
        let btrack = &mut buffers[bid.0 as usize];
        if btrack.last_was_write && btrack.last_queue == queue {
            epi_bar.buffer_barriers.push(BufferBarrierDesc {
                buffer: btrack.handle,
                offset: 0,
                size: WHOLE_SIZE,
                src_stage: btrack.stage,
                src_access: btrack.access,
                dst_stage: epi_buf_stage,
                dst_access: epi_buf_access,
            });
            metrics.generated_buffer_barriers += 1;
            btrack.stage = epi_buf_stage;
            btrack.access = epi_buf_access;
            btrack.visible_stages = epi_buf_stage;
            btrack.visible_accesses = epi_buf_access;
            btrack.last_was_write = false;
            btrack.last_was_atomic_overlap = false;
            btrack.last_batch_idx = Some(b_idx);
            btrack.last_queue = queue;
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
    images: &mut [ImageStateTrack],
    external_final_usages: &[(RdgImageId, RdgUsage)],
    b_idx: usize,
    batch_passes: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    if external_final_usages.is_empty() {
        return;
    }
    let mut final_bar = BarrierPlan::default();
    for &(img_id, final_usage) in external_final_usages {
        let img = &mut images[img_id.0 as usize];
        let (dst_layout, dst_stage, dst_access) =
            final_usage.vk_state_for_queue(RhiQueueKind::Graphics);
        transition_image_epilogue(
            img,
            dst_layout,
            dst_stage,
            dst_access,
            &mut final_bar,
            &mut metrics.generated_image_barriers,
            |sub| sub.last_batch_idx == Some(b_idx),
            |sub| {
                sub.layout != dst_layout
                    || (sub.last_was_write && sub.last_batch_idx == Some(b_idx))
            },
            |sub| {
                sub.layout = dst_layout;
                sub.stage = dst_stage;
                sub.access = dst_access;
                sub.last_was_write = false;
            },
        );
    }
    if !final_bar.is_empty() {
        batch_passes.push(CompiledPassSubmit::BarrierOnly {
            name: "RdgExternalOutputsFinalTransition",
            barriers: final_bar,
        });
    }
}

fn can_merge_dynamic_rendering(
    prev: &DynamicRenderingPassDesc,
    next: &DynamicRenderingPassDesc,
) -> bool {
    if prev.render_area != next.render_area
        || prev.color_attachments.len() != next.color_attachments.len()
    {
        return false;
    }
    let continuable = |op: LoadOp| matches!(op, LoadOp::Load | LoadOp::DontCare);
    for (a, b) in prev.color_attachments.iter().zip(&next.color_attachments) {
        if a.view != b.view || a.layout != b.layout || !continuable(b.load_op) {
            return false;
        }
    }
    match (prev.depth_attachment, next.depth_attachment) {
        (None, None) => true,
        (Some(a), Some(b)) => a.view == b.view && a.layout == b.layout && continuable(b.load_op),
        _ => false,
    }
}
