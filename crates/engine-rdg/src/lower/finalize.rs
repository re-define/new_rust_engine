//! Command lowering, split-event splicing, and `MergeRenderPasses` dynamic rendering fusion
//! with Prologue barrier hoisting & Epilogue split-event sinking.

use super::{LowerMetrics, SplitEvents};
use crate::*;
use engine_rhi::DynamicRenderingPassDesc;

/// Lowered pass paired with all its graphics access handles so `MergeRenderPasses` can safely hoist
/// conflict-free Prologue barriers across consecutive compatible `GraphicsSecondary` passes.
pub(super) struct LoweredPass {
    sets: u32,
    waits: u32,
    cmd: CompiledPassSubmit,
    clobbers: Vec<CompiledPassSubmit>,
    accessed_images: Vec<ImageHandle>,
    accessed_buffers: Vec<BufferHandle>,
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
    // Only dynamic render passes can merge. Track reads as well as writes:
    // hoisting a WAR barrier above the preceding reader loses the dependency.
    let (accessed_images, accessed_buffers) =
        if matches!(&pass.kind, GpuCommand::GraphicsSecondary { .. }) {
            (
                pass_imgs
                    .iter()
                    .map(|a| images[a.id.0 as usize].res.image)
                    .collect(),
                pass_bufs
                    .iter()
                    .map(|b| buffers[b.id.0 as usize].handle)
                    .collect(),
            )
        } else {
            (Vec::new(), Vec::new())
        };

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
        sets: 0,
        waits: 0,
        cmd,
        clobbers,
        accessed_images,
        accessed_buffers,
    }
}

/// True iff `ib` is a redundant same-layout ROP attachment WAW barrier on an attachment shared
/// between two consecutive compatible `GraphicsSecondary` passes being fused into ONE
/// `vkCmdBeginRendering` (rasterization order guarantees attachment coherency).
#[inline]
fn is_rp_attachment_barrier(ib: &ImageBarrierDesc) -> bool {
    if ib.old_layout != ib.new_layout {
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
/// - All remaining image/buffer barriers touch ZERO resources accessed by `prev`, so they can be
///   safely hoisted BEFORE `prev`'s `vkCmdBeginRendering`.
fn can_hoist_barriers(
    prev_accessed_images: &[ImageHandle],
    prev_accessed_buffers: &[BufferHandle],
    cur_bar: &BarrierPlan,
) -> bool {
    if !cur_bar.memory_barriers.is_empty() {
        return false;
    }
    if cur_bar
        .image_barriers
        .iter()
        .any(|ib| prev_accessed_images.contains(&ib.image) && !is_rp_attachment_barrier(ib))
    {
        return false;
    }
    if cur_bar
        .buffer_barriers
        .iter()
        .any(|bb| prev_accessed_buffers.contains(&bb.buffer))
    {
        return false;
    }
    true
}

#[derive(Default)]
struct ActiveRenderPass {
    accessed_images: Vec<ImageHandle>,
    accessed_buffers: Vec<BufferHandle>,
    pending_sets: u32,
}

impl ActiveRenderPass {
    fn clear(&mut self) {
        self.accessed_images.clear();
        self.accessed_buffers.clear();
        self.pending_sets = 0;
    }
}

fn try_merge_render_pass(
    prev: &mut CompiledPassSubmit,
    lowered: &LoweredPass,
    active: &mut ActiveRenderPass,
    metrics: &mut LowerMetrics,
) -> bool {
    let CompiledPassSubmit::GraphicsSecondary {
        name: cur_name,
        barriers: cur_bar,
        rendering: cur_ren,
        secondary_cmds: cur_cmds,
    } = &lowered.cmd
    else {
        return false;
    };
    let CompiledPassSubmit::GraphicsSecondary {
        name: prev_name,
        barriers: prev_bar,
        rendering: prev_ren,
        secondary_cmds: prev_cmds,
    } = prev
    else {
        return false;
    };
    if !can_merge_dynamic_rendering(prev_ren, cur_ren)
        || (!cur_bar.is_empty()
            && !can_hoist_barriers(&active.accessed_images, &active.accessed_buffers, cur_bar))
    {
        return false;
    }

    if !cur_bar.is_empty() {
        let mut hoisted_any = false;
        for ib in &cur_bar.image_barriers {
            if active.accessed_images.contains(&ib.image) && is_rp_attachment_barrier(ib) {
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
    active
        .accessed_images
        .extend_from_slice(&lowered.accessed_images);
    active
        .accessed_buffers
        .extend_from_slice(&lowered.accessed_buffers);
    active.pending_sets |= lowered.sets;
    metrics.merged_render_passes += 1;
    true
}

/// Splice Split Barrier `SetSplitEvent`/`WaitSplitEvent` passes, `ClobberResources` passes,
/// and merge consecutive compatible `GraphicsSecondary` passes with Prologue Barrier Hoisting
/// & Epilogue Split-Event Sinking (UE 5.10 `MergeRenderPasses`).
pub(super) fn splice_and_merge_passes(
    queue: RhiQueueKind,
    enable_merge: bool,
    local_compiled: &mut Vec<LoweredPass>,
    extra_passes: usize,
    splits: &mut SplitEvents,
    metrics: &mut LowerMetrics,
) -> Vec<CompiledPassSubmit> {
    let mut batch_passes: Vec<CompiledPassSubmit> =
        Vec::with_capacity(local_compiled.len() + splits.len() * 2 + extra_passes);
    for (producer, consumer, mask) in splits.masks() {
        local_compiled[producer].sets |= mask;
        local_compiled[consumer].waits |= mask;
    }
    // Track all accessed resources and deferred epilogue split-sets for the active merged RenderPass.
    let mut active = ActiveRenderPass::default();

    for lowered in local_compiled.drain(..) {
        let can_try_merge = enable_merge
            && queue == RhiQueueKind::Graphics
            && lowered.clobbers.is_empty()
            && lowered.waits == 0;
        let merged = can_try_merge
            && batch_passes
                .last_mut()
                .is_some_and(|prev| try_merge_render_pass(prev, &lowered, &mut active, metrics));

        if !merged {
            // Flush any sunk epilogue split-sets from the previous RenderPass before starting a new pass.
            splits.emit_sets(active.pending_sets, &mut batch_passes);
            splits.emit_waits(lowered.waits, &mut batch_passes);
            batch_passes.extend(lowered.clobbers);
            let is_gfx_rp = matches!(lowered.cmd, CompiledPassSubmit::GraphicsSecondary { .. });
            batch_passes.push(lowered.cmd);
            if is_gfx_rp {
                active.accessed_images = lowered.accessed_images;
                active.accessed_buffers = lowered.accessed_buffers;
                active.pending_sets = lowered.sets;
            } else {
                active.clear();
                splits.emit_sets(lowered.sets, &mut batch_passes);
            }
        }
    }

    splits.emit_sets(active.pending_sets, &mut batch_passes);
    batch_passes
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
