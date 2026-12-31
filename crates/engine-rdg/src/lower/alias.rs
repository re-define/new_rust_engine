//! Byte-interval ownership shared by the image and buffer heaps. IDs are
//! typed so the two sets of physical regions can never be mixed.
use crate::{AccessFlags, MemoryBarrierDesc, RdgAliasRegion, RhiQueueKind, StageFlags};

/// Build the physical-memory handoff barrier emitted when a new aliased resource claims
/// a byte range previously occupied by another resource in the same transient heap.
pub(super) fn handoff_barrier(
    prev_stage: StageFlags,
    prev_access: AccessFlags,
    dst_stage: StageFlags,
    dst_access: AccessFlags,
    clobber_stage: Option<StageFlags>,
) -> MemoryBarrierDesc {
    let (dst_stage, dst_access) = match clobber_stage {
        Some(stage) => (
            stage,
            AccessFlags::TRANSFER_WRITE | AccessFlags::MEMORY_READ,
        ),
        None => (dst_stage, dst_access | AccessFlags::MEMORY_READ),
    };
    MemoryBarrierDesc {
        src_stage: if prev_stage == StageFlags::NONE {
            StageFlags::TOP_OF_PIPE
        } else {
            prev_stage
        },
        src_access: prev_access,
        dst_stage,
        dst_access,
    }
}

#[derive(Clone, Copy)]
pub(super) struct AliasOccupant<Id> {
    id: Id,
    region: RdgAliasRegion,
    stage: StageFlags,
    access: AccessFlags,
    queue: RhiQueueKind,
}

/// Claim a physical range and return the local scope of any displaced users.
/// Remote users still trigger a handoff, synchronized through the queue wait.
pub(super) fn claim<Id: Copy + Eq>(
    users: &mut Vec<AliasOccupant<Id>>,
    id: Id,
    region: RdgAliasRegion,
    queue: RhiQueueKind,
    stage: StageFlags,
    access: AccessFlags,
    acquire_stage: StageFlags,
) -> Option<(StageFlags, AccessFlags)> {
    let mut scope = None;
    for old in users.iter_mut() {
        if old.id == id {
            // Different IDs never own overlapping bytes. A full claim on
            // this queue therefore rules out any handoff, unlike a fragment.
            if old.queue == queue && old.region == region {
                old.stage |= stage;
                old.access |= access;
                return None;
            }
            continue;
        }
        if !old.region.overlaps(region) {
            continue;
        }
        let (stages, accesses) = scope.get_or_insert((StageFlags::NONE, AccessFlags::NONE));
        if old.queue == queue {
            *stages |= old.stage;
            *accesses |= old.access;
        } else {
            // The first layout transition must be chained to the semaphore
            // wait. Remote memory accesses themselves are covered by the wait.
            *stages |= acquire_stage;
        }
    }
    if scope.is_some() {
        release_region(users, region);
    }
    users.push(AliasOccupant {
        id,
        region,
        stage,
        access,
        queue,
    });
    scope
}

fn release_region<Id: Copy>(users: &mut Vec<AliasOccupant<Id>>, claimed: RdgAliasRegion) {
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
