//! Multi-layer × multi-mip image aliasing handoff, per-subresource barrier emission,
//! smart split-barrier promotion, and `ClobberResources` NaN poisoning.

use super::LowerMetrics;
use crate::*;

/// Last users of an interval of transient image memory.
#[derive(Clone, Copy)]
pub(super) struct AliasOccupant {
    img_id: RdgImageId,
    region: RdgAliasRegion,
    stage: StageFlags,
    access: AccessFlags,
    queue: RhiQueueKind,
}

fn release_region(users: &mut Vec<AliasOccupant>, claimed: RdgAliasRegion) {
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

/// Per-batch state for coalescing long-span same-batch RAW image barriers into GPU split events.
pub(super) struct SplitEvents {
    pub(super) epilogue_sets: Vec<Vec<(u32, BarrierPlan)>>,
    pub(super) prologue_waits: Vec<Vec<(u32, BarrierPlan)>>,
    pair_event: HashMap<(usize, usize), u32>,
    pub(super) next_event_idx: u32,
}

impl SplitEvents {
    pub(super) fn new(num_local: usize) -> Self {
        Self {
            epilogue_sets: vec![Vec::new(); num_local],
            prologue_waits: vec![Vec::new(); num_local],
            pair_event: HashMap::new(),
            next_event_idx: 0,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_image_accesses(
    images: &mut [ImageStateTrack],
    subresources: &mut [SubresourceTrack],
    accesses: &[RdgImageAccess],
    queue: RhiQueueKind,
    b_idx: usize,
    local_pos: usize,
    debug: RdgDebugConfig,
    alias_occupants: &mut Vec<AliasOccupant>,
    splits: &mut SplitEvents,
    barriers: &mut BarrierPlan,
    clobbers: &mut Vec<CompiledPassSubmit>,
    metrics: &mut LowerMetrics,
) {
    for a in accesses {
        let img_idx = a.id.0 as usize;
        let total_mips = images[img_idx].res.mip_levels.max(1);
        let total_layers = images[img_idx].res.array_layers.max(1);
        let (mb, me) = a.resolved_mip_range(total_mips);
        let (lb, le) = a.resolved_layer_range(total_layers);
        let (dst_layout, dst_stage, dst_access) = a.usage.rhi_state_for_queue(queue);
        let img_handle = images[img_idx].res.image;
        let aspect = a.aspect.unwrap_or(images[img_idx].res.aspect);
        let is_write = a.usage.is_write();
        let is_storage_overlap = a.usage == RdgUsage::ComputeStorageOverlap;
        let mut clobber_this_image = false;
        let mut pending_clobber_alias_mem: Option<MemoryBarrierDesc> = None;

        // Transient Heap Aliasing Handoff check (`VK_IMAGE_CREATE_ALIAS_BIT`):
        if let Some(reg) = images[img_idx].alias {
            let mut prev_stage = StageFlags::NONE;
            let mut prev_access = AccessFlags::NONE;
            let mut need_alias_mem = false;
            for occ in alias_occupants.iter() {
                if occ.img_id != a.id && occ.region.overlaps(reg) {
                    if occ.queue == queue {
                        prev_stage |= occ.stage;
                        prev_access |= occ.access;
                    }
                    need_alias_mem = true;
                }
            }
            if need_alias_mem {
                let will_clobber = debug.clobber_resources
                    && is_write
                    && aspect == ImageAspect::COLOR
                    && queue != RhiQueueKind::Transfer;
                let alias_mem = MemoryBarrierDesc {
                    src_stage: if prev_stage == StageFlags::NONE {
                        StageFlags::TOP_OF_PIPE
                    } else {
                        prev_stage
                    },
                    src_access: prev_access,
                    dst_stage: if will_clobber {
                        StageFlags::ALL_TRANSFER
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
                    clobber_this_image = true;
                } else {
                    barriers.memory_barriers.push(alias_mem);
                }
                metrics.generated_aliasing_barriers += 1;
                for sub in images[img_idx].sub_slice_mut(subresources) {
                    sub.layout = ImageLayout::Undefined;
                    sub.stage = prev_stage | StageFlags::TOP_OF_PIPE;
                    sub.access = AccessFlags::NONE;
                    sub.visible_stages = StageFlags::NONE;
                    sub.visible_accesses = AccessFlags::NONE;
                    sub.ever_written = false;
                    sub.last_was_write = false;
                    sub.last_was_overlap = false;
                    sub.last_pass_in_batch = None;
                }
                release_region(alias_occupants, reg);
            } else if debug.clobber_resources
                && is_write
                && aspect == ImageAspect::COLOR
                && queue != RhiQueueKind::Transfer
                && (lb..le).all(|l| {
                    (mb..me).all(|m| !subresources[images[img_idx].sub_index(l, m)].ever_written)
                })
            {
                clobber_this_image = true;
            }
            if let Some(existing) = alias_occupants
                .iter_mut()
                .find(|occ| occ.img_id == a.id && occ.queue == queue)
            {
                existing.stage |= dst_stage;
                existing.access |= dst_access;
            } else {
                alias_occupants.push(AliasOccupant {
                    img_id: a.id,
                    region: reg,
                    stage: dst_stage,
                    access: dst_access,
                    queue,
                });
            }
        }

        // Optional UE `r.RDG.ClobberResources` poisoning for fresh/re-aliased color images:
        if clobber_this_image {
            let mut clob_bar = BarrierPlan::default();
            if let Some(mem) = pending_clobber_alias_mem {
                clob_bar.memory_barriers.push(mem);
            }
            clob_bar.image_barriers.push(ImageBarrierDesc {
                image: img_handle,
                aspect: ImageAspect::COLOR,
                base_mip: mb,
                mip_count: me - mb,
                base_layer: lb,
                layer_count: le - lb,
                src_stage: StageFlags::TOP_OF_PIPE,
                src_access: AccessFlags::NONE,
                dst_stage: StageFlags::ALL_TRANSFER,
                dst_access: AccessFlags::TRANSFER_WRITE,
                old_layout: ImageLayout::Undefined,
                new_layout: ImageLayout::General,
            });
            clobbers.push(CompiledPassSubmit::ClearColorImage {
                name: "RdgClobberColorImage",
                barriers: clob_bar,
                image: img_handle,
                layout: ImageLayout::General,
                color: [f32::NAN, 1000.0, 0.0, 1.0],
                base_mip: mb,
                mip_count: me - mb,
                base_layer: lb,
                layer_count: le - lb,
            });
            metrics.clobber_passes_injected += 1;
            for l in lb..le {
                for m in mb..me {
                    let sidx = images[img_idx].sub_index(l, m);
                    let sub = &mut subresources[sidx];
                    sub.layout = ImageLayout::General;
                    sub.stage = StageFlags::ALL_TRANSFER;
                    sub.access = AccessFlags::TRANSFER_WRITE;
                    sub.visible_stages = StageFlags::NONE;
                    sub.visible_accesses = AccessFlags::NONE;
                    sub.last_was_write = true;
                    sub.last_was_overlap = false;
                    sub.ever_written = true;
                    sub.last_batch_idx = Some(b_idx);
                    sub.last_pass_in_batch = None;
                    sub.last_queue = queue;
                }
            }
        }

        let full_range = mb == 0 && me == total_mips && lb == 0 && le == total_layers;
        let uniform_state = full_range && {
            let subs = images[img_idx].sub_slice(subresources);
            subs[1..].iter().all(|s| *s == subs[0])
        };

        let mut emit_img_transition = |sub: &mut SubresourceTrack,
                                       base_mip: u32,
                                       mip_count: u32,
                                       base_layer: u32,
                                       layer_count: u32| {
            let same_batch = sub.last_batch_idx == Some(b_idx);
            let same_queue = sub.last_queue == queue;
            let already_visible = !sub.ever_written
                || !same_queue
                || (sub.visible_stages.contains(dst_stage)
                    && sub.visible_accesses.contains(dst_access));
            if sub.layout == dst_layout && !sub.last_was_write && !is_write && already_visible {
                metrics.merged_read_barriers_saved += 1;
                if same_queue && sub.last_batch_idx.is_some() {
                    sub.stage |= dst_stage;
                    sub.access |= dst_access;
                } else {
                    sub.stage = dst_stage;
                    sub.access = dst_access;
                }
                sub.visible_stages |= dst_stage;
                sub.visible_accesses |= dst_access;
                sub.last_pass_in_batch = Some(local_pos);
                sub.last_batch_idx = Some(b_idx);
                sub.last_queue = queue;
                return;
            }
            // Consecutive disjoint-pixel `ComputeStorageOverlap` dispatches on the same
            // queue in `General` layout execute concurrently without a WAW barrier.
            if same_queue
                && sub.layout == dst_layout
                && sub.last_was_overlap
                && is_storage_overlap
                && sub.stage == dst_stage
            {
                sub.stage |= dst_stage;
                sub.access |= dst_access;
                sub.last_pass_in_batch = Some(local_pos);
                sub.last_batch_idx = Some(b_idx);
                sub.last_queue = queue;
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
                image: img_handle,
                aspect,
                base_mip,
                mip_count,
                base_layer,
                layer_count,
                src_stage,
                src_access,
                dst_stage,
                dst_access,
                old_layout: sub.layout,
                new_layout: dst_layout,
            };

            // Smarter Split-Barrier gating:
            // Only split when an actual image layout transition is required AND there is at least
            // one independent pass in between (`gap >= 2`); same-layout `General -> General`
            // compute transitions fold cheaply into a single Sync2 global `VkMemoryBarrier2`.
            let is_layout_change = sub.layout != dst_layout;
            let can_split = debug.enable_split_barriers
                && is_layout_change
                && same_batch
                && sub.last_was_write
                && sub.layout != ImageLayout::Undefined
                && src_stage != StageFlags::TOP_OF_PIPE
                && matches!(sub.last_pass_in_batch, Some(p) if local_pos >= p + 2)
                && (splits
                    .pair_event
                    .contains_key(&(sub.last_pass_in_batch.unwrap(), local_pos))
                    || (splits.next_event_idx as usize) < MAX_SPLIT_BARRIER_EVENTS);

            if can_split {
                let prod_pos = sub.last_pass_in_batch.unwrap();
                if let Some(&ev) = splits.pair_event.get(&(prod_pos, local_pos)) {
                    if let Some((_, plan)) = splits.epilogue_sets[prod_pos]
                        .iter_mut()
                        .find(|(e, _)| *e == ev)
                    {
                        plan.image_barriers.push(desc);
                    }
                    if let Some((_, plan)) = splits.prologue_waits[local_pos]
                        .iter_mut()
                        .find(|(e, _)| *e == ev)
                    {
                        plan.image_barriers.push(desc);
                    }
                } else {
                    let ev = splits.next_event_idx;
                    splits.next_event_idx += 1;
                    splits.pair_event.insert((prod_pos, local_pos), ev);
                    let mut sp = BarrierPlan::default();
                    sp.image_barriers.push(desc);
                    splits.epilogue_sets[prod_pos].push((ev, sp.clone()));
                    splits.prologue_waits[local_pos].push((ev, sp));
                    metrics.split_barrier_events += 1;
                }
                metrics.generated_image_barriers += 1;
            } else {
                barriers.image_barriers.push(desc);
                metrics.generated_image_barriers += 1;
            }

            sub.layout = dst_layout;
            if is_write {
                sub.stage = dst_stage;
                sub.access = dst_access;
                sub.ever_written = true;
                sub.visible_stages = StageFlags::NONE;
                sub.visible_accesses = AccessFlags::NONE;
            } else {
                if !sub.last_was_write && same_queue && sub.last_batch_idx.is_some() {
                    sub.stage |= dst_stage;
                    sub.access |= dst_access;
                } else {
                    sub.stage = dst_stage;
                    sub.access = dst_access;
                }
                sub.visible_stages |= dst_stage;
                sub.visible_accesses |= dst_access;
            }
            sub.last_was_write = is_write;
            sub.last_was_overlap = is_storage_overlap;
            sub.last_pass_in_batch = Some(local_pos);
            sub.last_batch_idx = Some(b_idx);
            sub.last_queue = queue;
        };

        if uniform_state {
            let mut rep = images[img_idx].sub_slice(subresources)[0];
            emit_img_transition(&mut rep, 0, REMAINING_MIP_LEVELS, 0, REMAINING_ARRAY_LAYERS);
            for sub in images[img_idx].sub_slice_mut(subresources) {
                *sub = rep;
            }
        } else {
            for l in lb..le {
                for m in mb..me {
                    let sidx = images[img_idx].sub_index(l, m);
                    let sub = &mut subresources[sidx];
                    emit_img_transition(sub, m, 1, l, 1);
                }
            }
        }
    }
}
