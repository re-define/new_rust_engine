//! Command lowering (including Deferred Setup/Execute resolution), split-event splicing,
//! RenderPass merging with Prologue barrier hoisting & Epilogue sinking, and per-subresource
//! cross-queue epilogue transitions.

use super::LowerMetrics;
use super::images::SplitEvents;
use crate::batches::BatchPlan;
use crate::*;
use engine_rhi::DynamicRenderingPassDesc;

/// Lowered pass paired with its written handles so `MergeRenderPasses` can safely hoist
/// conflict-free Prologue barriers across consecutive compatible `GraphicsSecondary` passes.
pub(super) struct LoweredPass {
    pub(super) cmd: CompiledPassSubmit,
    pub(super) clobbers: Vec<CompiledPassSubmit>,
    pub(super) written_images: Vec<engine_rhi::ImageHandle>,
    pub(super) written_buffers: Vec<BufferHandle>,
}

pub(super) fn lower_command(
    images: &[ImageStateTrack],
    buffers: &[BufferStateTrack],
    pass_images: &[RdgImageAccess],
    pass_buffers: &[RdgBufferRange],
    pass: GpuSystem,
    barriers: BarrierPlan,
    clobbers: Vec<CompiledPassSubmit>,
) -> LoweredPass {
    let pass_imgs = pass.image_slice(pass_images);
    let pass_bufs = pass.buffer_slice(pass_buffers);
    let written_images: Vec<engine_rhi::ImageHandle> = pass_imgs
        .iter()
        .filter(|a| a.usage.is_write())
        .map(|a| images[a.id.0 as usize].res.image)
        .collect();
    let written_buffers: Vec<BufferHandle> = pass_bufs
        .iter()
        .filter(|b| b.usage.is_write())
        .map(|b| buffers[b.id.0 as usize].handle)
        .collect();

    let cmd = match pass.kind {
        GpuCommand::External(dispatch) => CompiledPassSubmit::External {
            name: pass.name,
            barriers,
            dispatch,
            images: pass_imgs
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
        GpuCommand::FillBuffer {
            buffer,
            offset,
            size,
            value,
        } => CompiledPassSubmit::FillBuffer {
            name: pass.name,
            barriers,
            buffer: buffers[buffer.0 as usize].handle,
            offset,
            size,
            value,
        },
        GpuCommand::CopyBuffer {
            src,
            src_offset,
            dst,
            dst_offset,
            size,
        } => CompiledPassSubmit::CopyBuffer {
            name: pass.name,
            barriers,
            src: buffers[src.0 as usize].handle,
            src_offset,
            dst: buffers[dst.0 as usize].handle,
            dst_offset,
            size,
        },
    };

    LoweredPass {
        cmd,
        clobbers,
        written_images,
        written_buffers,
    }
}

/// True iff `ib` is a redundant same-layout ROP attachment WAW barrier on an attachment shared
/// between two consecutive compatible `GraphicsSecondary` passes being fused into ONE
/// `vkCmdBeginRendering` (Vulkan rasterization order guarantees attachment coherency).
#[inline]
fn is_elidable_rp_attachment_barrier(
    prev_written_images: &[engine_rhi::ImageHandle],
    ib: &ImageBarrierDesc,
) -> bool {
    if ib.old_layout != ib.new_layout || !prev_written_images.contains(&ib.image) {
        return false;
    }
    let rop_color = StageFlags::COLOR_ATTACHMENT_OUTPUT;
    let rop_depth = StageFlags::EARLY_FRAGMENT_TESTS | StageFlags::LATE_FRAGMENT_TESTS;
    match ib.new_layout {
        ImageLayout::ColorAttachmentOptimal => {
            rop_color.contains(ib.src_stage) && rop_color.contains(ib.dst_stage)
        }
        ImageLayout::DepthAttachmentOptimal => {
            rop_depth.contains(ib.src_stage) && rop_depth.contains(ib.dst_stage)
        }
        _ => false,
    }
}

/// True iff `cur_bar` can be merged with `prev`'s RenderPass:
/// - Redundant shared ROP attachment WAW barriers are elided upon fusion.
/// - All remaining image/buffer barriers touch ZERO resources written by `prev`, so they can be
///   safely hoisted BEFORE `prev`'s `vkCmdBeginRendering`!
fn can_hoist_barriers(
    prev_written_images: &[engine_rhi::ImageHandle],
    prev_written_buffers: &[BufferHandle],
    cur_bar: &BarrierPlan,
) -> bool {
    if !cur_bar.memory_barriers.is_empty() {
        return false;
    }
    if cur_bar.image_barriers.iter().any(|ib| {
        prev_written_images.contains(&ib.image)
            && !is_elidable_rp_attachment_barrier(prev_written_images, ib)
    }) {
        return false;
    }
    if cur_bar
        .buffer_barriers
        .iter()
        .any(|bb| prev_written_buffers.contains(&bb.buffer))
    {
        return false;
    }
    true
}

/// Splice Split Barrier `SetSplitEvent`/`WaitSplitEvent` passes, `ClobberResources` passes,
/// and merge consecutive compatible `GraphicsSecondary` passes with Prologue Barrier Hoisting
/// & Epilogue Split-Event Sinking (UE 5.10 `MergeRenderPasses`).
pub(super) fn splice_and_merge_passes(
    queue: RhiQueueKind,
    enable_merge: bool,
    local_compiled: Vec<LoweredPass>,
    splits: &mut SplitEvents,
    metrics: &mut LowerMetrics,
) -> Vec<CompiledPassSubmit> {
    let mut batch_passes: Vec<CompiledPassSubmit> =
        Vec::with_capacity(local_compiled.len() + (splits.next_event_idx as usize) * 2);
    // Track written resources and deferred epilogue split-sets for the active merged RenderPass.
    let mut prev_rp_written_images: Vec<engine_rhi::ImageHandle> = Vec::new();
    let mut prev_rp_written_buffers: Vec<BufferHandle> = Vec::new();
    let mut pending_rp_epilogue_sets: Vec<(u32, BarrierPlan)> = Vec::new();

    for (local_pos, lowered) in local_compiled.into_iter().enumerate() {
        let mut prologue_waits = std::mem::take(&mut splits.prologue_waits[local_pos]);
        let mut epilogue_sets = std::mem::take(&mut splits.epilogue_sets[local_pos]);

        let can_try_merge = enable_merge
            && queue == RhiQueueKind::Graphics
            && lowered.clobbers.is_empty()
            && prologue_waits.is_empty()
            && matches!(lowered.cmd, CompiledPassSubmit::GraphicsSecondary { .. })
            && matches!(
                batch_passes.last(),
                Some(CompiledPassSubmit::GraphicsSecondary { .. })
            );

        let mut merged = false;
        if can_try_merge
            && let CompiledPassSubmit::GraphicsSecondary {
                name: ref cur_name,
                barriers: ref cur_bar,
                rendering: ref cur_ren,
                secondary_cmds: ref cur_cmds,
            } = lowered.cmd
            && let Some(CompiledPassSubmit::GraphicsSecondary {
                name: prev_name,
                barriers: prev_bar,
                rendering: prev_ren,
                secondary_cmds: prev_cmds,
            }) = batch_passes.last_mut()
            && can_merge_dynamic_rendering(prev_ren, cur_ren)
            && (cur_bar.is_empty()
                || can_hoist_barriers(&prev_rp_written_images, &prev_rp_written_buffers, cur_bar))
        {
            if !cur_bar.is_empty() {
                let mut hoisted_any = false;
                for ib in &cur_bar.image_barriers {
                    if is_elidable_rp_attachment_barrier(&prev_rp_written_images, ib) {
                        metrics.generated_image_barriers =
                            metrics.generated_image_barriers.saturating_sub(1);
                    } else {
                        prev_bar.image_barriers.push(*ib);
                        hoisted_any = true;
                    }
                }
                if !cur_bar.buffer_barriers.is_empty() {
                    prev_bar
                        .buffer_barriers
                        .extend_from_slice(&cur_bar.buffer_barriers);
                    hoisted_any = true;
                }
                if hoisted_any {
                    metrics.merged_render_passes_hoisted += 1;
                }
            }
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
            prev_rp_written_images.extend_from_slice(&lowered.written_images);
            prev_rp_written_buffers.extend_from_slice(&lowered.written_buffers);
            pending_rp_epilogue_sets.append(&mut epilogue_sets);
            metrics.merged_render_passes += 1;
            merged = true;
        }

        if !merged {
            // Flush any sunk epilogue split-sets from the previous RenderPass before starting a new pass.
            for (ev, sp) in pending_rp_epilogue_sets.drain(..) {
                batch_passes.push(CompiledPassSubmit::SetSplitEvent {
                    name: "RdgSplitBarrierSet",
                    event_idx: ev,
                    barriers: sp,
                });
            }
            for (ev, sp) in prologue_waits.drain(..) {
                batch_passes.push(CompiledPassSubmit::WaitSplitEvent {
                    name: "RdgSplitBarrierWait",
                    event_idx: ev,
                    barriers: sp,
                });
            }
            for clob in lowered.clobbers {
                batch_passes.push(clob);
            }
            let is_gfx_rp = matches!(lowered.cmd, CompiledPassSubmit::GraphicsSecondary { .. });
            batch_passes.push(lowered.cmd);
            if is_gfx_rp {
                prev_rp_written_images = lowered.written_images;
                prev_rp_written_buffers = lowered.written_buffers;
                pending_rp_epilogue_sets = epilogue_sets;
            } else {
                prev_rp_written_images.clear();
                prev_rp_written_buffers.clear();
                for (ev, sp) in epilogue_sets {
                    batch_passes.push(CompiledPassSubmit::SetSplitEvent {
                        name: "RdgSplitBarrierSet",
                        event_idx: ev,
                        barriers: sp,
                    });
                }
            }
        }
    }

    for (ev, sp) in pending_rp_epilogue_sets {
        batch_passes.push(CompiledPassSubmit::SetSplitEvent {
            name: "RdgSplitBarrierSet",
            event_idx: ev,
            barriers: sp,
        });
    }
    batch_passes
}

/// Unified uniform-vs-per-subresource image transition helper shared by cross-queue epilogues (5E)
/// and frame-end external output final transitions (5F).
#[allow(clippy::too_many_arguments)]
fn transition_image_epilogue_range(
    img: &ImageStateTrack,
    subresources: &mut [SubresourceTrack],
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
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
    let total_mips = img.res.mip_levels.max(1);
    let total_layers = img.res.array_layers.max(1);
    let (mb, me) = if mip_count == 0 {
        (0, total_mips)
    } else {
        (base_mip, (base_mip + mip_count).min(total_mips))
    };
    let (lb, le) = if layer_count == 0 {
        (0, total_layers)
    } else {
        (base_layer, (base_layer + layer_count).min(total_layers))
    };
    let full = mb == 0 && me == total_mips && lb == 0 && le == total_layers;
    let uniform = full && {
        let subs = img.sub_slice(subresources);
        subs[1..].iter().all(|s| *s == subs[0])
    };
    let make_barrier = |sub: &SubresourceTrack, bm: u32, mc: u32, bl: u32, lc: u32| {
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
            base_mip: bm,
            mip_count: mc,
            base_layer: bl,
            layer_count: lc,
            src_stage,
            src_access,
            dst_stage,
            dst_access,
            old_layout: sub.layout,
            new_layout: dst_layout,
        }
    };
    if uniform {
        let sub0 = img.sub_slice(subresources)[0];
        if needs(&sub0) {
            barriers.image_barriers.push(make_barrier(
                &sub0,
                0,
                REMAINING_MIP_LEVELS,
                0,
                REMAINING_ARRAY_LAYERS,
            ));
            *generated_image_barriers += 1;
            for sub in img.sub_slice_mut(subresources) {
                update(sub);
            }
        }
    } else {
        for l in lb..le {
            for m in mb..me {
                let sidx = img.sub_index(l, m);
                let sub = &mut subresources[sidx];
                if needs(sub) {
                    barriers.image_barriers.push(make_barrier(sub, m, 1, l, 1));
                    *generated_image_barriers += 1;
                    update(sub);
                }
            }
        }
    }
}

/// 5E. Per-Subresource / Per-Usage Cross-Queue Epilogue Transitions (before Fork/Join Signal!).
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_cross_queue_epilogue(
    images: &mut [ImageStateTrack],
    subresources: &mut [SubresourceTrack],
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
    for tr in &bplan.epilogue_read_images {
        let img = &images[tr.id.0 as usize];
        let (dst_layout, epi_img_stage, epi_img_access) = tr.target_usage.rhi_state_for_queue(queue);
        transition_image_epilogue_range(
            img,
            subresources,
            tr.base_mip,
            tr.mip_count,
            tr.base_layer,
            tr.layer_count,
            dst_layout,
            epi_img_stage,
            epi_img_access,
            &mut epi_bar,
            &mut metrics.generated_image_barriers,
            |sub| sub.last_queue == queue && sub.last_batch_idx.is_some(),
            |sub| sub.layout != dst_layout || sub.last_was_write,
            |sub| {
                sub.layout = dst_layout;
                sub.stage = epi_img_stage;
                sub.access = epi_img_access;
                sub.visible_stages = epi_img_stage;
                sub.visible_accesses = epi_img_access;
                sub.last_was_write = false;
                sub.last_was_overlap = false;
                sub.last_batch_idx = Some(b_idx);
                sub.last_queue = queue;
            },
        );
    }
    let (epi_buf_stage, epi_buf_access) =
        RdgBufferUsage::AllShaderStorageRead.rhi_state_for_queue(queue);
    for &bid in &bplan.epilogue_read_buffers {
        let btrack = &mut buffers[bid.0 as usize];
        if !btrack.subranges.is_empty() {
            for sr in &mut btrack.subranges {
                if sr.last_was_write && sr.last_queue == queue {
                    epi_bar.buffer_barriers.push(BufferBarrierDesc {
                        buffer: btrack.handle,
                        offset: sr.offset,
                        size: sr.size,
                        src_stage: sr.stage,
                        src_access: sr.access,
                        dst_stage: epi_buf_stage,
                        dst_access: epi_buf_access,
                    });
                    metrics.generated_buffer_barriers += 1;
                    sr.stage = epi_buf_stage;
                    sr.access = epi_buf_access;
                    sr.visible_stages = epi_buf_stage;
                    sr.visible_accesses = epi_buf_access;
                    sr.last_was_write = false;
                    sr.last_was_atomic_overlap = false;
                    sr.last_batch_idx = Some(b_idx);
                    sr.last_queue = queue;
                }
            }
            if btrack.whole.last_was_write && btrack.whole.last_queue == queue {
                btrack.whole.last_was_write = false;
            }
        } else {
            let w = &mut btrack.whole;
            if w.last_was_write && w.last_queue == queue {
                epi_bar.buffer_barriers.push(BufferBarrierDesc {
                    buffer: btrack.handle,
                    offset: 0,
                    size: WHOLE_SIZE,
                    src_stage: w.stage,
                    src_access: w.access,
                    dst_stage: epi_buf_stage,
                    dst_access: epi_buf_access,
                });
                metrics.generated_buffer_barriers += 1;
                w.stage = epi_buf_stage;
                w.access = epi_buf_access;
                w.visible_stages = epi_buf_stage;
                w.visible_accesses = epi_buf_access;
                w.last_was_write = false;
                w.last_was_atomic_overlap = false;
                w.last_batch_idx = Some(b_idx);
                w.last_queue = queue;
            }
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
    subresources: &mut [SubresourceTrack],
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
        let img = &images[img_id.0 as usize];
        let (dst_layout, dst_stage, dst_access) =
            final_usage.rhi_state_for_queue(RhiQueueKind::Graphics);
        transition_image_epilogue_range(
            img,
            subresources,
            0,
            0,
            0,
            0,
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
                sub.last_was_overlap = false;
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
