//! Byte-interval ownership shared by the image and buffer heaps. IDs are
//! typed so the two sets of physical regions can never be mixed.
use crate::{AccessFlags, RdgAliasRegion, RhiQueueKind, StageFlags};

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
) -> Option<(StageFlags, AccessFlags)> {
    let mut scope = None;
    for old in users
        .iter()
        .filter(|old| old.id != id && old.region.overlaps(region))
    {
        let (stages, accesses) = scope.get_or_insert((StageFlags::NONE, AccessFlags::NONE));
        if old.queue == queue {
            *stages |= old.stage;
            *accesses |= old.access;
        }
    }
    if scope.is_some() {
        release_region(users, region);
    }
    if let Some(existing) = users
        .iter_mut()
        .find(|old| old.id == id && old.queue == queue)
    {
        existing.stage |= stage;
        existing.access |= access;
    } else {
        users.push(AliasOccupant {
            id,
            region,
            stage,
            access,
            queue,
        });
    }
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
