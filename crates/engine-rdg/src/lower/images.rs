//! Multi-layer × multi-mip image aliasing handoff, per-subresource barrier emission,
//! smart split-barrier promotion, and `ClobberResources` NaN poisoning.

use super::alias::{AliasOccupant, claim, handoff_barrier};
use super::{PassLowerCtx, PassOutput, SplitEvents};
use crate::*;

#[derive(Clone, Copy)]
struct ImageAccessSpec {
    id: RdgImageId,
    handle: ImageHandle,
    aspect: ImageAspect,
    dst_layout: ImageLayout,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
    is_write: bool,
    is_storage_overlap: bool,
}

#[derive(Clone, Copy)]
struct SubresourceRange {
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
}

pub(super) fn lower_image_accesses(
    images: &[ImageStateTrack],
    subresources: &mut [SubresourceTrack],
    accesses: &[RdgImageAccess],
    ctx: PassLowerCtx,
    alias_occupants: &mut Vec<AliasOccupant<RdgImageId>>,
    splits: &mut SplitEvents,
    out: &mut PassOutput<'_>,
) {
    for a in accesses {
        let img_idx = a.id.0 as usize;
        let total_mips = images[img_idx].mip_count() as u32;
        let total_layers = images[img_idx].layer_count() as u32;
        let (mb, me) = a.resolved_mip_range(total_mips);
        let (lb, le) = a.resolved_layer_range(total_layers);
        let (dst_layout, dst_stage, dst_access) = a.usage.rhi_state_for_queue(ctx.queue);
        let spec = ImageAccessSpec {
            id: a.id,
            handle: images[img_idx].res.image,
            aspect: a.aspect.unwrap_or(images[img_idx].res.aspect),
            dst_layout,
            dst_stage,
            dst_access,
            is_write: a.usage.is_write(),
            is_storage_overlap: a.usage == RdgUsage::ComputeStorageOverlap,
        };

        handle_image_alias_and_clobber(
            &images[img_idx],
            subresources,
            spec,
            (mb, me, lb, le),
            ctx,
            alias_occupants,
            out,
        );

        let full_range = mb == 0 && me == total_mips && lb == 0 && le == total_layers;
        if full_range && images[img_idx].is_uniform(subresources) {
            let mut rep = images[img_idx].sub_slice(subresources)[0];
            emit_subresource_transition(
                &mut rep,
                spec,
                SubresourceRange {
                    base_mip: 0,
                    mip_count: REMAINING_MIP_LEVELS,
                    base_layer: 0,
                    layer_count: REMAINING_ARRAY_LAYERS,
                },
                ctx,
                splits,
                out,
            );
            for sub in images[img_idx].sub_slice_mut(subresources) {
                *sub = rep;
            }
        } else {
            for l in lb..le {
                for m in mb..me {
                    let sidx = images[img_idx].sub_index(l, m);
                    emit_subresource_transition(
                        &mut subresources[sidx],
                        spec,
                        SubresourceRange {
                            base_mip: m,
                            mip_count: 1,
                            base_layer: l,
                            layer_count: 1,
                        },
                        ctx,
                        splits,
                        out,
                    );
                }
            }
        }
    }
}

fn handle_image_alias_and_clobber(
    img: &ImageStateTrack,
    subresources: &mut [SubresourceTrack],
    spec: ImageAccessSpec,
    (mb, me, lb, le): (u32, u32, u32, u32),
    ctx: PassLowerCtx,
    alias_occupants: &mut Vec<AliasOccupant<RdgImageId>>,
    out: &mut PassOutput<'_>,
) {
    let Some(reg) = img.alias else {
        return;
    };
    let can_clobber = ctx.debug.clobber_resources
        && spec.is_write
        && spec.aspect == ImageAspect::COLOR
        && ctx.queue != RhiQueueKind::Transfer;
    let mut clobber_this_image = false;
    let mut pending_clobber_alias_mem = None;
    let mut clear_src_stage = StageFlags::TOP_OF_PIPE;

    // Transient Heap Aliasing Handoff check (`VK_IMAGE_CREATE_ALIAS_BIT`):
    if let Some((prev_stage, prev_access)) = claim(
        alias_occupants,
        spec.id,
        reg,
        ctx.queue,
        spec.dst_stage,
        spec.dst_access,
        if can_clobber {
            StageFlags::ALL_TRANSFER
        } else {
            spec.dst_stage
        },
    ) {
        let alias_mem = handoff_barrier(
            prev_stage,
            prev_access,
            spec.dst_stage,
            spec.dst_access,
            can_clobber.then_some(StageFlags::ALL_TRANSFER),
        );
        if can_clobber {
            clear_src_stage = alias_mem.src_stage;
            pending_clobber_alias_mem = Some(alias_mem);
            clobber_this_image = true;
        } else {
            out.barriers.memory_barriers.push(alias_mem);
        }
        out.metrics.generated_aliasing_barriers += 1;
        for sub in img.sub_slice_mut(subresources) {
            sub.layout = ImageLayout::Undefined;
            sub.stage = prev_stage;
            sub.last_batch_idx = None;
            sub.last_queue = ctx.queue;
            sub.access = AccessFlags::NONE;
            sub.visible_stages = StageFlags::NONE;
            sub.visible_accesses = AccessFlags::NONE;
            sub.ever_written = false;
            sub.last_was_write = false;
            sub.last_was_overlap = false;
            sub.last_pass_in_batch = None;
        }
    } else if can_clobber
        && (lb..le).all(|l| (mb..me).all(|m| !subresources[img.sub_index(l, m)].ever_written))
    {
        clobber_this_image = true;
    }

    // Optional UE `r.RDG.ClobberResources` poisoning for fresh/re-aliased color images:
    if !clobber_this_image {
        return;
    }
    let mut clob_bar = BarrierPlan::default();
    if let Some(mem) = pending_clobber_alias_mem {
        clob_bar.memory_barriers.push(mem);
    }
    clob_bar.image_barriers.push(ImageBarrierDesc {
        image: spec.handle,
        aspect: ImageAspect::COLOR,
        base_mip: mb,
        mip_count: me - mb,
        base_layer: lb,
        layer_count: le - lb,
        src_stage: clear_src_stage,
        src_access: AccessFlags::NONE,
        dst_stage: StageFlags::ALL_TRANSFER,
        dst_access: AccessFlags::TRANSFER_WRITE,
        old_layout: ImageLayout::Undefined,
        new_layout: ImageLayout::General,
    });
    out.clobbers.push(CompiledPassSubmit::ClearColorImage {
        name: "RdgClobberColorImage",
        barriers: clob_bar,
        image: spec.handle,
        layout: ImageLayout::General,
        color: [f32::NAN, 1000.0, 0.0, 1.0],
        base_mip: mb,
        mip_count: me - mb,
        base_layer: lb,
        layer_count: le - lb,
    });
    out.metrics.clobber_passes_injected += 1;
    for l in lb..le {
        for m in mb..me {
            let sub = &mut subresources[img.sub_index(l, m)];
            sub.layout = ImageLayout::General;
            sub.stage = StageFlags::ALL_TRANSFER;
            sub.access = AccessFlags::TRANSFER_WRITE;
            sub.visible_stages = StageFlags::NONE;
            sub.visible_accesses = AccessFlags::NONE;
            sub.last_was_write = true;
            sub.last_was_overlap = false;
            sub.ever_written = true;
            sub.last_batch_idx = Some(ctx.batch_idx);
            sub.last_pass_in_batch = None;
            sub.last_queue = ctx.queue;
        }
    }
}

fn emit_subresource_transition(
    sub: &mut SubresourceTrack,
    spec: ImageAccessSpec,
    range: SubresourceRange,
    ctx: PassLowerCtx,
    splits: &mut SplitEvents,
    out: &mut PassOutput<'_>,
) {
    let same_batch = sub.last_batch_idx == Some(ctx.batch_idx);
    let same_queue = sub.last_queue == ctx.queue;
    let already_visible = !sub.ever_written
        || !same_queue
        || (sub.visible_stages.contains(spec.dst_stage)
            && sub.visible_accesses.contains(spec.dst_access));
    if sub.layout == spec.dst_layout && !sub.last_was_write && !spec.is_write && already_visible {
        out.metrics.merged_read_barriers_saved += 1;
        if same_queue && sub.last_batch_idx.is_some() {
            sub.stage |= spec.dst_stage;
            sub.access |= spec.dst_access;
        } else {
            sub.stage = spec.dst_stage;
            sub.access = spec.dst_access;
        }
        sub.visible_stages |= spec.dst_stage;
        sub.visible_accesses |= spec.dst_access;
        sub.last_pass_in_batch = Some(ctx.local_pos);
        sub.last_batch_idx = Some(ctx.batch_idx);
        sub.last_queue = ctx.queue;
        return;
    }
    // Consecutive disjoint-pixel `ComputeStorageOverlap` dispatches on the same
    // queue in `General` layout execute concurrently without a WAW barrier.
    if same_queue
        && sub.layout == spec.dst_layout
        && sub.last_was_overlap
        && spec.is_storage_overlap
        && sub.stage == spec.dst_stage
    {
        sub.access |= spec.dst_access;
        sub.last_pass_in_batch = Some(ctx.local_pos);
        sub.last_batch_idx = Some(ctx.batch_idx);
        return;
    }

    let (src_stage, src_access) = if !same_queue && sub.last_batch_idx.is_some() {
        (StageFlags::TOP_OF_PIPE, AccessFlags::NONE)
    } else if sub.last_was_write {
        (sub.stage, sub.access)
    } else {
        (sub.stage, AccessFlags::NONE)
    };

    let desc = ImageBarrierDesc {
        image: spec.handle,
        aspect: spec.aspect,
        base_mip: range.base_mip,
        mip_count: range.mip_count,
        base_layer: range.base_layer,
        layer_count: range.layer_count,
        src_stage,
        src_access,
        dst_stage: spec.dst_stage,
        dst_access: spec.dst_access,
        old_layout: sub.layout,
        new_layout: spec.dst_layout,
    };

    // Split only long-span layout transitions after an actual write.
    // Same-layout barriers and pairs beyond the batch cap remain inline.
    let split = ctx.debug.enable_split_barriers
        && same_batch
        && sub.last_was_write
        && sub.layout != spec.dst_layout
        && sub.layout != ImageLayout::Undefined
        && src_stage != StageFlags::TOP_OF_PIPE
        && sub.last_pass_in_batch.is_some_and(|producer| {
            ctx.local_pos >= producer + 2 && splits.try_add(producer, ctx.local_pos, desc)
        });
    if !split {
        out.barriers.image_barriers.push(desc);
    }
    out.metrics.generated_image_barriers += 1;

    sub.layout = spec.dst_layout;
    if spec.is_write {
        sub.stage = spec.dst_stage;
        sub.access = spec.dst_access;
        sub.ever_written = true;
        sub.visible_stages = StageFlags::NONE;
        sub.visible_accesses = AccessFlags::NONE;
    } else {
        if !sub.last_was_write && same_queue && sub.last_batch_idx.is_some() {
            sub.stage |= spec.dst_stage;
            sub.access |= spec.dst_access;
        } else {
            sub.stage = spec.dst_stage;
            sub.access = spec.dst_access;
        }
        sub.visible_stages |= spec.dst_stage;
        sub.visible_accesses |= spec.dst_access;
    }
    sub.last_was_write = spec.is_write;
    sub.last_was_overlap = spec.is_storage_overlap;
    sub.last_pass_in_batch = Some(ctx.local_pos);
    sub.last_batch_idx = Some(ctx.batch_idx);
    sub.last_queue = ctx.queue;
}
