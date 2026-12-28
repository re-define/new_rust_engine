//! Persistent Two-Ended GPUScene instance slot management.
//!
//! Dynamic / ECS entities occupy `[0 .. dyn_high_water)` growing upward via a stable
//! free-list, while `StaticPage` / `FastGeoStaticCluster` blocks occupy
//! `[static_low_water .. MAX_INSTANCES)` growing downward. Adding or removing dynamic
//! entities never shifts or invalidates static GPU slots, eliminating cascading static
//! dirty patches on every streaming/spawn frame.
use super::{
    DrawIndexedIndirectCmd, GpuDrawInstance, GpuInstancePatch, GpuPrevModel,
    INST_FLAG_MOTION_INVALID, PREV_MODEL_NONE,
};
use crate::snapshot::FrameColumn;
use anyhow::{Result, ensure};
use engine_core::EntityId;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Inactive slot marker written when a dynamic entity or static block departs.
/// Linear-scan GPU shaders (`cull_frustum`, `shadow_indexed`, `vsm_invalidate`,
/// `world_occluders`) skip `bounds_sphere.w < 0.0` in a single branch.
pub(super) const TOMBSTONE_INSTANCE: GpuDrawInstance = GpuDrawInstance {
    model_row0: [0.0; 4],
    model_row1: [0.0; 4],
    model_row2: [0.0; 4],
    bounds_sphere: [0.0, 0.0, 0.0, -1.0],
    tint_packed: 0,
    mesh_and_material: 0,
    prev_model_and_group: PREV_MODEL_NONE,
    skin_offset: u32::MAX,
    prev_skin_offset: u32::MAX,
    flags_and_skin: INST_FLAG_MOTION_INVALID,
    assembly_slice: 0,
    motion_key: 0,
};

/// Neither a physical GPU slot nor an assembly table offset identifies a
/// surface. Include the geometry upload revision so replacing a mesh at an
/// unchanged AssetId invalidates visibility history and the shadow cache.
pub(super) fn history_key(id: EntityId, revision: u32) -> u32 {
    id.index ^ id.generation.wrapping_mul(0x9e37_79b9) ^ revision.wrapping_mul(0x85eb_ca6b)
}

/// O(1) per-frame slot deduplicator for `GpuInstancePatch` scatter lists.
///
/// Guarantees every `dst_slot` appears at most once per frame in `patches`, preventing
/// parallel GPU threads in `GpuSceneDirtyScatterPass` (`shaders/geometry/gpu_scene_scatter.slang`) from
/// performing torn 112-byte struct writes when a departing slot is tombstoned and reused
/// by an incoming entity or static/HLOD page in the same frame.
#[derive(Default)]
pub(super) struct PatchTracker {
    stamp: Vec<u32>,
    pos: Vec<u32>,
    epoch: u32,
}

impl PatchTracker {
    pub fn begin(&mut self, limit: usize) {
        if self.stamp.len() < limit {
            self.stamp.resize(limit, 0);
            self.pos.resize(limit, 0);
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    pub fn push(&mut self, patches: &mut Vec<GpuInstancePatch>, slot: u32, inst: GpuDrawInstance) {
        let s = slot as usize;
        if s >= self.stamp.len() {
            self.stamp.resize(s + 1, 0);
            self.pos.resize(s + 1, 0);
        }
        if self.stamp[s] == self.epoch {
            let idx = self.pos[s] as usize;
            patches[idx].inst = inst;
        } else {
            self.stamp[s] = self.epoch;
            self.pos[s] = patches.len() as u32;
            patches.push(GpuInstancePatch {
                dst_slot: slot,
                inst,
            });
        }
    }
}

#[derive(Default)]
pub(super) struct Instances {
    current: FrameColumn<u32>,
    active_entities: Vec<(EntityId, u32)>,
    slot_seen_epoch: Vec<u64>,
    occupied: Vec<bool>,
    free_slots: BinaryHeap<Reverse<u32>>,
    assign_epoch: u64,
    pub dyn_high_water: usize,
    pub slots: Vec<u32>,
    pub dag: DagOrder,
    pub previous: Vec<GpuDrawInstance>,
    pub groups: Vec<u32>,
    pub blocks: super::blocks::Blocks,
    pub patches: Vec<GpuInstancePatch>,
    pub patch_tracker: PatchTracker,
    pub motion: Vec<GpuPrevModel>,
    pub indirect: Vec<DrawIndexedIndirectCmd>,
}

impl Instances {
    #[cfg(test)]
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            blocks: super::blocks::Blocks::with_capacity(capacity),
            ..Default::default()
        }
    }

    #[inline]
    pub fn ensure_previous_len(&mut self, len: usize) {
        if self.previous.len() < len {
            self.previous.resize(len, TOMBSTONE_INSTANCE);
        }
    }

    /// Assign stable persistent slots inside `[0 .. dyn_high_water)` for every live
    /// dynamic/ECS entity. Surviving entities never move, even when neighboring entities
    /// spawn or despawn; departing slots emit a tombstone patch and return to the min-heap.
    pub fn assign(
        &mut self,
        ids: impl ExactSizeIterator<Item = EntityId> + Clone,
        limit: usize,
    ) -> Result<()> {
        let n = ids.len();
        ensure!(
            n <= limit,
            "frame needs {n} GPU instances, capacity is {limit}"
        );
        self.ensure_previous_len(limit);
        self.patches.clear();
        self.patch_tracker.begin(limit);
        self.motion.clear();
        self.indirect.clear();
        self.dag
            .begin(self.dyn_high_water, self.blocks.static_low_water());

        self.assign_epoch = self.assign_epoch.wrapping_add(1).max(1);
        let epoch = self.assign_epoch;
        self.slots.clear();
        self.slots.reserve(n);

        // 1. Keep every surviving entity at its exact previous slot.
        for id in ids.clone() {
            if let Some(&old_slot) = self.current.get(&id) {
                let s = old_slot as usize;
                if s < limit {
                    ensure!(
                        self.slot_seen_epoch[s] != epoch,
                        "duplicate render entity {id:?}"
                    );
                    self.slot_seen_epoch[s] = epoch;
                    self.slots.push(old_slot);
                    continue;
                }
            }
            self.slots.push(u32::MAX);
        }

        // 2. Retire departed entities, returning their slots and emitting GPU tombstones.
        let mut write = 0usize;
        for read in 0..self.active_entities.len() {
            let (old_id, old_slot) = self.active_entities[read];
            let s = old_slot as usize;
            if s < self.slot_seen_epoch.len() && self.slot_seen_epoch[s] == epoch {
                self.active_entities[write] = (old_id, old_slot);
                write += 1;
            } else {
                self.current.remove(&old_id);
                if s < self.occupied.len() {
                    self.occupied[s] = false;
                }
                self.free_slots.push(Reverse(old_slot));
                if s < self.previous.len() && self.previous[s] != TOMBSTONE_INSTANCE {
                    self.previous[s] = TOMBSTONE_INSTANCE;
                    self.patch_tracker
                        .push(&mut self.patches, old_slot, TOMBSTONE_INSTANCE);
                }
            }
        }
        self.active_entities.truncate(write);

        // 3. Allocate lowest available persistent slots for incoming entities.
        for (slot_out, id) in self.slots.iter_mut().zip(ids) {
            if *slot_out != u32::MAX {
                continue;
            }
            // Reject duplicate incoming entities (same id appearing twice in the new set).
            ensure!(
                self.current.get(&id).is_none(),
                "render snapshot contains a duplicate, invalid or recycled entity"
            );
            let assigned = loop {
                if let Some(Reverse(cand)) = self.free_slots.pop() {
                    let c = cand as usize;
                    if c < limit && c < self.occupied.len() && !self.occupied[c] {
                        break c;
                    }
                } else {
                    let next = self.dyn_high_water;
                    ensure!(
                        next < limit,
                        "dynamic GPU instance span exhausted capacity {limit}"
                    );
                    self.dyn_high_water = next + 1;
                    if self.occupied.len() < self.dyn_high_water {
                        self.occupied.resize(self.dyn_high_water, false);
                        self.slot_seen_epoch.resize(self.dyn_high_water, 0);
                    }
                    break next;
                }
            };
            if assigned >= self.dyn_high_water {
                self.dyn_high_water = assigned + 1;
            }
            self.occupied[assigned] = true;
            self.slot_seen_epoch[assigned] = epoch;
            let s32 = assigned as u32;
            self.current.insert(id, s32);
            self.active_entities.push((id, s32));
            *slot_out = s32;
        }

        // 4. Trim trailing retired slots to keep `dyn_high_water` tight.
        while self.dyn_high_water > 0 && !self.occupied[self.dyn_high_water - 1] {
            self.dyn_high_water -= 1;
        }
        ensure!(
            self.current.len() == n,
            "render snapshot contains a duplicate, invalid or recycled entity"
        );
        Ok(())
    }
}

/// The persistent GPU table keeps its stable destinations. A much smaller list
/// groups resolved NDAG slots by class and Morton tile for wave-sized cull cells.
/// Only crossings of an 8 m tile, slot changes or class changes require a sort.
#[derive(Default)]
pub(super) struct DagOrder {
    keys: Vec<u64>,
    status: Vec<SlotStatus>,
    updates: Vec<u32>,
    slots: Vec<u32>,
    merged: Vec<u32>,
    count: usize,
    version: u64,
}

#[derive(Clone, Copy)]
enum SlotStatus {
    Retired,
    Stable,
    Moved,
}

impl DagOrder {
    #[cfg(test)]
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    fn begin(&mut self, dyn_end: usize, static_low: usize) {
        self.count = 0;
        self.updates.clear();
        let len = self.status.len();
        let d = dyn_end.min(len);
        self.status[..d].fill(SlotStatus::Retired);
        if static_low < len {
            self.status[static_low.max(d)..].fill(SlotStatus::Retired);
        }
    }

    fn spread(v: f32) -> u32 {
        let mut x = ((v * 0.125).floor() + 32768.).clamp(0., 65535.) as u32;
        x = (x | (x << 8)) & 0x00ff00ff;
        x = (x | (x << 4)) & 0x0f0f0f0f;
        x = (x | (x << 2)) & 0x33333333;
        (x | (x << 1)) & 0x55555555
    }

    pub fn add(&mut self, slot: u32, inst: &GpuDrawInstance) {
        let [x, _, z, _] = inst.bounds_sphere;
        let class = if inst.assembly_transform_count() > 0 {
            2u64
        } else {
            u64::from(inst.skin_offset != u32::MAX || inst.prev_model_idx() != PREV_MODEL_NONE)
        };
        let key = (class << 32) | u64::from(Self::spread(x) | (Self::spread(z) << 1));
        let i = slot as usize;
        if i >= self.keys.len() {
            self.keys.resize(i + 1, u64::MAX);
            self.status.resize(i + 1, SlotStatus::Retired);
        }
        self.status[i] = if self.keys[i] == key {
            SlotStatus::Stable
        } else {
            self.keys[i] = key;
            self.updates.push(slot);
            SlotStatus::Moved
        };
        self.count += 1;
    }

    pub fn reuse(&mut self, range: std::ops::Range<usize>) {
        if range.end > self.status.len() {
            self.keys.resize(range.end, u64::MAX);
            self.status.resize(range.end, SlotStatus::Retired);
        }
        self.count += range.len();
        self.status[range].fill(SlotStatus::Stable);
    }

    #[cfg(test)]
    pub fn finish(&mut self) -> &[u32] {
        self.finish_with_version().0
    }

    pub fn finish_with_version(&mut self) -> (&[u32], u64) {
        if self.updates.is_empty() && self.count == self.slots.len() {
            return (&self.slots, self.version);
        }
        self.version = self.version.wrapping_add(1).max(1);
        // A moving character should not cause the entire forest to be sorted.
        // Stable destinations form an already ordered run, even if ECS rows
        // changed order or one resident cell replaced another at capacity.
        let key = |slot: u32| (self.keys[slot as usize], slot);
        self.updates.sort_unstable_by_key(|&slot| key(slot));
        let mut incoming = self.updates.iter().copied().peekable();
        self.merged.clear();
        self.merged.reserve(self.count);
        for &slot in &self.slots {
            match self.status[slot as usize] {
                SlotStatus::Retired => self.keys[slot as usize] = u64::MAX,
                SlotStatus::Moved => {}
                SlotStatus::Stable => {
                    let current = (self.keys[slot as usize], slot);
                    while let Some(&next) = incoming.peek() {
                        if (self.keys[next as usize], next) >= current {
                            break;
                        }
                        self.merged.push(next);
                        incoming.next();
                    }
                    self.merged.push(slot);
                }
            }
        }
        self.merged.extend(incoming);
        debug_assert_eq!(self.merged.len(), self.count);
        std::mem::swap(&mut self.merged, &mut self.slots);
        (&self.slots, self.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(index: u32) -> EntityId {
        EntityId::new(index, 1)
    }

    #[test]
    fn stable_dynamic_slots_never_shift_survivors_and_tombstone_departures() -> Result<()> {
        let mut insts = Instances::default();
        insts.assign([id(1), id(2), id(3)].into_iter(), 64)?;
        assert_eq!(insts.slots, [0, 1, 2]);
        assert_eq!(insts.dyn_high_water, 3);
        insts.previous[1] = GpuDrawInstance {
            bounds_sphere: [1.0, 2.0, 3.0, 4.0],
            ..Default::default()
        };

        // Removing entity 2 keeps entity 3 at slot 2 and emits a tombstone for slot 1.
        insts.assign([id(1), id(3)].into_iter(), 64)?;
        assert_eq!(insts.slots, [0, 2]);
        assert_eq!(insts.dyn_high_water, 3);
        assert_eq!(insts.patches.len(), 1);
        assert_eq!(insts.patches[0].dst_slot, 1);
        assert!(insts.patches[0].inst.bounds_sphere[3] < 0.0);

        // New entity 4 reuses freed slot 1 without bumping high-water.
        insts.assign([id(1), id(3), id(4)].into_iter(), 64)?;
        assert_eq!(insts.slots, [0, 2, 1]);
        assert_eq!(insts.dyn_high_water, 3);
        let live4 = GpuDrawInstance {
            bounds_sphere: [5.0, 6.0, 7.0, 2.0],
            mesh_and_material: GpuDrawInstance::pack_mesh_and_material(0, 9),
            ..Default::default()
        };
        insts.previous[1] = live4;
        insts.patch_tracker.push(&mut insts.patches, 1, live4);

        // Same-frame depart + reuse of slot 1 must emit ONLY ONE patch (the live entity),
        // never both a tombstone and a live instance racing in `GpuSceneDirtyScatterPass`.
        insts.assign([id(1), id(3), id(5)].into_iter(), 64)?;
        assert_eq!(insts.slots, [0, 2, 1]);
        let live5 = GpuDrawInstance {
            bounds_sphere: [8.0, 9.0, 10.0, 3.0],
            mesh_and_material: GpuDrawInstance::pack_mesh_and_material(0, 12),
            ..Default::default()
        };
        insts.previous[1] = live5;
        insts.patch_tracker.push(&mut insts.patches, 1, live5);
        assert_eq!(insts.patches.len(), 1);
        assert_eq!(insts.patches[0].dst_slot, 1);
        assert_eq!(insts.patches[0].inst, live5);
        Ok(())
    }

    #[test]
    fn spatial_order_tracks_streaming_slots_motion_and_draw_class() {
        let mut order = DagOrder::default();
        let rigid = |x: f32| GpuDrawInstance {
            skin_offset: u32::MAX,
            prev_model_and_group: PREV_MODEL_NONE,
            bounds_sphere: [x, 0., 0., 1.],
            ..Default::default()
        };
        let skinned = GpuDrawInstance {
            skin_offset: 0,
            ..rigid(-35.)
        };
        let assembly = GpuDrawInstance {
            assembly_slice: GpuDrawInstance::pack_assembly_slice(0, 3),
            ..rigid(-43.)
        };
        order.begin(16, 16);
        for (slot, row) in [(8, rigid(9.)), (2, rigid(-1.)), (7, assembly), (4, skinned)] {
            order.add(slot, &row);
        }
        assert_eq!(order.finish(), &[2, 8, 4, 7]);
        let v1 = order.version();
        order.begin(16, 16);
        for (slot, row) in [
            (8, rigid(11.)),
            (2, rigid(-3.)),
            (7, assembly),
            (4, skinned),
        ] {
            order.add(slot, &row);
        }
        assert!(
            order.updates.is_empty(),
            "movement inside one tile should preserve the cached order"
        );
        assert_eq!(order.finish(), &[2, 8, 4, 7]);
        assert_eq!(order.version(), v1, "unchanged order must not bump version");
        order.begin(16, 16);
        for (slot, row) in [
            (8, rigid(-12.)),
            (2, rigid(-3.)),
            (1, skinned),
            (4, rigid(9.)),
        ] {
            order.add(slot, &row);
        }
        assert_eq!(order.finish(), &[8, 2, 4, 1]);
        assert_ne!(order.version(), v1);
        order.begin(16, 16);
        order.add(8, &rigid(-12.));
        assert_eq!(order.finish(), &[8]);
        order.begin(16, 16);
        assert!(order.finish().is_empty());
    }

    #[test]
    fn spatial_merge_matches_full_sort_during_reorder_and_slot_reuse() {
        let mut order = DagOrder::default();
        for frame in 0..128 {
            order.begin(128, 128);
            let mut expected = Vec::new();
            for i in 0..127 {
                let slot = (i * 13 + frame) % 127;
                if (slot ^ frame) % 5 == 1 || frame % 20 == 19 {
                    continue;
                }
                let x = ((slot * 17 + frame / 8) % 61) as f32 - 30.;
                let z = (slot % 17) as f32;
                let moving = (slot + frame / 13) % 7 == 0;
                let inst = GpuDrawInstance {
                    skin_offset: u32::MAX,
                    prev_model_and_group: if moving { 0 } else { PREV_MODEL_NONE },
                    bounds_sphere: [x, 0., z, 1.],
                    ..Default::default()
                };
                order.add(slot as u32, &inst);
                let key = (
                    u64::from(moving),
                    u64::from(DagOrder::spread(x) | (DagOrder::spread(z) << 1)),
                    slot as u32,
                );
                expected.push((key, slot as u32));
            }
            expected.sort_unstable();
            let want: Vec<u32> = expected.into_iter().map(|(_, s)| s).collect();
            assert_eq!(order.finish(), want.as_slice());
        }
    }

    #[test]
    fn duplicate_and_recycled_ids_are_rejected() {
        let mut insts = Instances::default();
        assert!(insts.assign([id(4), id(4)].into_iter(), 8).is_err());
        assert!(
            insts
                .assign([id(4), EntityId::new(4, 2)].into_iter(), 8)
                .is_err()
        );
    }
}
