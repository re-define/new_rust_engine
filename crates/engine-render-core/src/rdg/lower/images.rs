//! Image aliasing handoff, per-subresource barrier emission, and split-barrier promotion.

use super::LowerMetrics;
use crate::rdg::*;

/// Last users of an interval of transient memory. One image may have
/// users on both queues, or leave several disjoint live intervals.
#[derive(Clone, Copy)]
pub(super) struct AliasOccupant {
    img_id: RdgImageId,
    region: RdgAliasRegion,
    stage: StageFlags,
    access: AccessFlags,
    queue: RhiQueueKind,
}

fn release_region(users: &mut Vec<AliasOccupant>, claimed: RdgAliasRegion) {
    // A small target may reuse just the middle of a large allocation.
    // Keep both sides for subsequent handoffs to different images.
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

/// Per-batch state for coalescing distant same-batch RAW image barriers into GPU split events.
pub(super) struct SplitEvents {
    pub(super) epilogue_sets: Vec<Vec<(u32, BarrierPlan)>>,
    pub(super) prologue_waits: Vec<Vec<(u32, BarrierPlan)>>,
    /// Coalesce all Split Barrier resources sharing the same `(prod_pos, local_pos)` into 1 `VkEvent`!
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
    accesses: &[RdgImageAccess],
    queue: RhiQueueKind,
    b_idx: usize,
    local_pos: usize,
    enable_split_barriers: bool,
    alias_occupants: &mut Vec<AliasOccupant>,
    splits: &mut SplitEvents,
    barriers: &mut BarrierPlan,
    metrics: &mut LowerMetrics,
) {
    for a in accesses {
        let img_idx = a.id.0 as usize;
        let total_mips = images[img_idx].res.mip_levels.max(1);
        let (mb, me) = a.resolved_mip_range(total_mips);
        let (dst_layout, dst_stage, dst_access) = a.usage.vk_state_for_queue(queue);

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
                barriers.memory_barriers.push(MemoryBarrierDesc {
                    src_stage: if prev_stage == StageFlags::NONE {
                        StageFlags::TOP_OF_PIPE
                    } else {
                        prev_stage
                    },
                    src_access: prev_access,
                    dst_stage,
                    // Aliases can be read through a different image view/cache.
                    // Cover those reads even for a write-only first use: waiting
                    // on a later split image barrier only scopes that image.
                    dst_access: dst_access | AccessFlags::MEMORY_READ,
                });
                metrics.generated_aliasing_barriers += 1;
                // Reset subresource layouts to UNDEFINED since physical memory was overwritten
                for sub in &mut images[img_idx].mips {
                    sub.layout = ImageLayout::Undefined;
                    // Also order the discard transition against old uses.
                    sub.stage = prev_stage | StageFlags::TOP_OF_PIPE;
                    sub.access = AccessFlags::NONE;
                    sub.visible_stages = StageFlags::NONE;
                    sub.visible_accesses = AccessFlags::NONE;
                    sub.ever_written = false;
                    sub.last_was_write = false;
                    sub.last_pass_in_batch = None;
                }
                release_region(alias_occupants, reg);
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

        // Check if whole-image range has uniform state -> emit single coalesced barrier!
        let full_range = mb == 0 && me == total_mips;
        let uniform_state = full_range
            && images[img_idx].mips[1..]
                .iter()
                .all(|s| *s == images[img_idx].mips[0]);

        let img_handle = images[img_idx].res.image;
        let aspect = images[img_idx].res.aspect;
        let is_write = a.usage.is_write();

        let mut emit_img_transition =
            |sub: &mut SubresourceTrack, base_mip: u32, mip_count: u32| {
                // Same-queue consecutive batches (e.g. Graphics Batch 0 -> Graphics Batch 2 across a Fork)
                // have NO semaphore between them, so barriers must still reference `sub.stage/access`!
                // Opposite-queue transitions have a Timeline Semaphore guaranteeing memory visibility.
                let same_batch = sub.last_batch_idx == Some(b_idx);
                let same_queue = sub.last_queue == queue;
                let already_visible = !sub.ever_written
                    || !same_queue
                    || (sub.visible_stages.contains(dst_stage)
                        && sub.visible_accesses.contains(dst_access));
                if sub.layout == dst_layout && !sub.last_was_write && !is_write && already_visible {
                    // Pure Read->Read in identical layout with already-visible cache scope: ZERO barrier!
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

                let (src_stage, src_access) = if !same_queue && sub.last_batch_idx.is_some() {
                    // Cross-queue: Timeline Semaphore already made writes visible!
                    (StageFlags::TOP_OF_PIPE, AccessFlags::NONE)
                } else if sub.last_was_write {
                    (sub.stage, sub.access)
                } else {
                    // WAR or initial UNDEFINED transition: execution dependency only
                    (sub.stage, AccessFlags::NONE)
                };

                let desc = ImageBarrierDesc {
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
                };

                // Promote distant same-batch RAW barriers (`local_pos >= prod + 2`) to coalesced Split Events!
                let can_split = enable_split_barriers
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
                sub.last_pass_in_batch = Some(local_pos);
                sub.last_batch_idx = Some(b_idx);
                sub.last_queue = queue;
            };

        if uniform_state {
            let mut rep = images[img_idx].mips[0];
            emit_img_transition(&mut rep, 0, REMAINING_MIP_LEVELS);
            for sub in &mut images[img_idx].mips {
                *sub = rep;
            }
        } else {
            for m in mb..me {
                let sub = &mut images[img_idx].mips[m as usize];
                emit_img_transition(sub, m, 1);
            }
        }
    }
}
