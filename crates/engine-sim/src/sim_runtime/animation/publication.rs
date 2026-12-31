//! Stable current slices in a retired snapshot. Only the active actors need
//! a second (previous display) slice. No buffer is borrowed across dispatch.
use super::*;
#[cfg(test)]
mod tests;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PosePublicationStats {
    /// Published after the worker stage, including interpolated displays.
    pub written: usize,
    /// Distant `UAFMass` silhouette actors aliasing a phase-bucket leader's `SkinMatrices` slice.
    pub crowd_aliased: usize,
    /// Dormant poses copied into cold, stale or newly laid-out storage.
    pub restored: usize,
    /// Dormant poses retained at their original addresses.
    pub reused: usize,
    /// FK work versus all addressable mesh joints among this frame's jobs.
    pub solved_joints: usize,
    pub total_joints: usize,
}

#[derive(Default, Copy, Clone)]
struct Slot {
    start: u32,
    count: u32,
}

impl Slot {
    fn slice(self) -> (u32, u32) {
        (self.start, self.count)
    }
    fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.count) as usize
    }
}

#[derive(Default)]
pub(crate) struct PosePublication {
    pub(crate) current: SkinSlices,
    pub(crate) previous: SkinSlices,
    pub(crate) stats: PosePublicationStats,
    world: u64,
    tick: u64,
    foliage: usize,
    slots: Vec<Slot>,
    resident: usize,
    // Last two compatible snapshots. Older returns get a complete refill.
    frames: [Option<u64>; 2],
    restore_candidates: Vec<usize>,
}

impl PosePublication {
    fn invalidate(&self, world: &World, count: usize, foliage: usize) -> bool {
        self.world != world.world_id()
            || self.slots.len() != count
            || self.foliage != foliage
            || world.delta::<AgentActivity>(self.tick).has_removed()
            || world.delta::<crate::BoneCollider>(self.tick).has_any()
            // The cursor is taken after publishing, so this only sees external
            // mutations (including checkpoint restores), not our own workers.
            || world.delta::<UafInstance>(self.tick).has_any()
    }

    pub(super) fn size_changed(&self, index: usize, count: usize) -> bool {
        self.slots
            .get(index)
            .is_none_or(|slot| slot.count as usize != count)
    }

    fn layout(
        &mut self,
        world: &World,
        ids: &[EntityId],
        foliage: usize,
        inputs: &[ActorInput],
        rigs: &HashMap<AssetId, RigBinding>,
    ) -> Result<()> {
        self.current.clear();
        self.previous.clear();
        self.slots.clear();
        self.frames = [None; 2];
        self.world = world.world_id();
        self.foliage = foliage;
        let mut first = foliage;
        let mut poses = world.column_reader::<UafInstance>();
        let mut jobs = inputs.iter().peekable();
        for (index, &id) in ids.iter().enumerate() {
            let job = jobs.next_if(|i| i.index == index);
            let count = poses(id).map_or(0, |pose| {
                job.and_then(|i| rigs.get(&i.skeleton))
                    .map_or(pose.palette.len(), |rig| rig.skeleton.joint_names.len())
            });
            let slot = Slot {
                start: first.try_into()?,
                count: count.try_into()?,
            };
            first += count;
            if count > 0 {
                self.current.insert(id, slot.slice());
                self.previous.insert(id, slot.slice());
            }
            self.slots.push(slot);
        }
        anyhow::ensure!(
            first <= u32::MAX as usize / 2,
            "skin palette offsets exceed u32"
        );
        self.resident = first;
        Ok(())
    }

    /// Stable slots survive activity changes. In a pipelined frame the retired
    /// copy is one display behind the last one. Fix only actors that stopped
    /// producing poses in between. In particular, a pause freezes *displayed*
    /// physical overrides, not the unmodified UAF source.
    fn restore(
        &mut self,
        scratch: &mut [Mat4],
        world: &World,
        ids: &[EntityId],
        inputs: &[ActorInput],
        physical: &HashMap<EntityId, crate::physical::PhysicalPose>,
        reusable: bool,
    ) {
        if reusable
            && self
                .restore_candidates
                .iter()
                .copied()
                .eq(inputs.iter().map(|i| i.index))
        {
            return;
        }
        let mut poses = world.column_reader::<UafInstance>();
        let mut now = inputs.iter().map(|i| i.index).peekable();
        let mut restore = |index: usize| {
            while now.peek().is_some_and(|&i| i < index) {
                now.next();
            }
            if now.peek() == Some(&index) {
                return false;
            }
            let slot = self.slots[index];
            if slot.count == 0 {
                return false;
            }
            let id = ids[index];
            let pose = poses(id).expect("validated resident pose");
            let previous = physical
                .get(&id)
                .map(|p| p.previous.as_slice())
                .filter(|p| p.len() == slot.count as usize)
                .unwrap_or(&pose.palette);
            scratch[slot.range()].copy_from_slice(previous);
            // An aliased follower left its own slot unwritten in the last
            // submission. When that second buffer returns it needs one more
            // repair, even if the follower is still asleep.
            let was_aliased = self.current.get(&id).is_some_and(|&s| s != slot.slice());
            self.current.insert(id, slot.slice());
            self.previous.insert(id, slot.slice());
            self.stats.restored += 1;
            was_aliased
        };
        if reusable {
            self.restore_candidates.retain(|&index| restore(index));
        } else {
            self.restore_candidates.clear();
            self.restore_candidates
                .extend((0..ids.len()).filter(|&index| restore(index)));
        }
        let repair_aliases = !self.restore_candidates.is_empty();
        self.restore_candidates
            .extend(inputs.iter().map(|i| i.index));
        if repair_aliases {
            self.restore_candidates.sort_unstable();
        }
    }

    pub(super) fn copy_current<'a>(
        &mut self,
        entity: EntityId,
        index: usize,
        source: &[Mat4],
        matrices: &'a mut [Mat4],
    ) -> &'a mut [Mat4] {
        let slot = self.slots[index];
        let target = &mut matrices[slot.range()];
        target.copy_from_slice(source);
        self.current.insert(entity, slot.slice());
        self.stats.written += 1;
        target
    }

    /// Alias a distant `UAFMass` crowd actor directly to its phase-bucket leader's `SkinMatrices` slice.
    pub(super) fn alias_current(&mut self, entity: EntityId, leader_index: usize) {
        let slice = self.slots[leader_index].slice();
        if slice.1 > 0 {
            self.current.insert(entity, slice);
            self.stats.crowd_aliased += 1;
        }
    }

    pub(super) fn finish(&mut self, world: &World) {
        self.stats.reused = self
            .current
            .len()
            .saturating_sub(self.stats.written + self.stats.crowd_aliased + self.stats.restored);
        self.tick = world.change_tick();
    }
}

impl AnimationScratch {
    pub(super) fn prepare_palettes(
        &mut self,
        world: &World,
        ids: &[EntityId],
        frame: u64,
        foliage: usize,
        resize: bool,
        recycled: (Option<u64>, Vec<Mat4>),
    ) -> Result<Vec<Mat4>> {
        let cache = &mut self.publication;
        if resize || cache.invalidate(world, ids.len(), foliage) {
            cache.layout(world, ids, foliage, &self.inputs, &self.rigs.entries)?;
        }
        let (source, mut matrices) = recycled;
        let reusable =
            source.is_some() && cache.frames.contains(&source) && matrices.len() >= cache.resident;
        cache.frames = [Some(frame), cache.frames[0]];
        cache.stats = PosePublicationStats::default();
        let history = self
            .inputs
            .iter()
            .map(|i| cache.slots[i.index].count as usize)
            .sum::<usize>();
        let needed = cache.resident + history;
        if matrices.capacity() > needed.saturating_mul(4)
            && matrices.capacity() * size_of::<Mat4>() > 4 * 1024 * 1024
        {
            matrices.truncate(cache.resident);
            matrices.shrink_to(needed);
        }
        matrices.resize(cache.resident, Mat4::IDENTITY);
        matrices.reserve(history);
        cache.restore(
            &mut matrices,
            world,
            ids,
            &self.inputs,
            &self.physical,
            reusable,
        );
        Ok(matrices)
    }
}
