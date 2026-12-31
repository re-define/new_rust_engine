//! Persistent Two-Ended GPUScene instance slot management.
//!
//! Dynamic / ECS entities occupy `[0 .. dyn_high_water)` growing upward via a stable
//! free-list, while `StaticPage` / `FastGeoStaticCluster` blocks occupy
//! `[static_low_water .. MAX_INSTANCES)` growing downward. Keep destinations stable
//! except where the regions collide as one side grows.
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
/// performing torn 96-byte instance writes when a departing slot is tombstoned and reused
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
        debug_assert!(s < self.stamp.len());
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
    /// A slot is live iff it was kept or assigned in this epoch.
    slot_seen_epoch: Vec<u32>,
    free_slots: BinaryHeap<Reverse<u32>>,
    assign_epoch: u32,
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

    /// Reserve the required static suffix before retaining dynamic slots. Only
    /// survivors in that suffix must move, reusing lower holes in snapshot order.
    pub fn assign(
        &mut self,
        ids: impl ExactSizeIterator<Item = EntityId> + Clone,
        static_rows: usize,
    ) -> Result<()> {
        let n = ids.len();
        let capacity = self.blocks.capacity();
        let total = n.saturating_add(static_rows);
        ensure!(
            total <= capacity,
            "frame needs {total} GPU instances, capacity is {capacity}"
        );
        let limit = capacity - static_rows;
        if self.previous.len() < capacity {
            self.previous.resize(capacity, TOMBSTONE_INSTANCE);
        }
        self.patches.clear();
        self.patch_tracker.begin(capacity);
        self.motion.clear();
        self.indirect.clear();
        self.dag
            .begin(self.dyn_high_water, self.blocks.static_low_water());

        self.assign_epoch = self.assign_epoch.wrapping_add(1);
        if self.assign_epoch == 0 {
            self.slot_seen_epoch.fill(0);
            self.assign_epoch = 1;
        }
        let epoch = self.assign_epoch;
        self.slots.clear();
        self.slots.reserve(n);

        // 1. Keep surviving entities whose slots still fit below the static suffix.
        let mut incoming = 0;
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
            incoming += 1;
            self.slots.push(u32::MAX);
        }

        // If the set did not change, even a reordering needs neither pass.
        if n - incoming < self.active_entities.len() {
            self.active_entities.retain(|&(id, slot)| {
                let i = slot as usize;
                if self.slot_seen_epoch[i] == epoch {
                    return true;
                }
                self.current.remove(&id);
                self.free_slots.push(Reverse(slot));
                if self.previous[i] != TOMBSTONE_INSTANCE {
                    self.previous[i] = TOMBSTONE_INSTANCE;
                    self.patch_tracker
                        .push(&mut self.patches, slot, TOMBSTONE_INSTANCE);
                }
                false
            });
        }
        if incoming > 0 {
            self.assign_incoming(ids, limit)?;
        }
        while self.dyn_high_water > 0 && self.slot_seen_epoch[self.dyn_high_water - 1] != epoch {
            self.dyn_high_water -= 1;
        }
        ensure!(
            self.current.len() == n,
            "render snapshot contains a duplicate, invalid or recycled entity"
        );
        Ok(())
    }

    fn assign_incoming(&mut self, ids: impl Iterator<Item = EntityId>, limit: usize) -> Result<()> {
        // All surviving slots were stamped before consulting the free list.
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
                    if c < limit && self.slot_seen_epoch[c] != self.assign_epoch {
                        break c;
                    }
                } else {
                    let next = self.dyn_high_water;
                    ensure!(
                        next < limit,
                        "dynamic GPU instance span exhausted capacity {limit}"
                    );
                    self.dyn_high_water = next + 1;
                    if self.slot_seen_epoch.len() < self.dyn_high_water {
                        self.slot_seen_epoch.resize(self.dyn_high_water, 0);
                    }
                    break next;
                }
            };
            if assigned >= self.dyn_high_water {
                self.dyn_high_water = assigned + 1;
            }
            self.slot_seen_epoch[assigned] = self.assign_epoch;
            let s32 = assigned as u32;
            self.current.insert(id, s32);
            self.active_entities.push((id, s32));
            *slot_out = s32;
        }

        Ok(())
    }

    pub(super) fn publish_dynamic(&mut self, rows: &[(bool, GpuDrawInstance)], force: bool) {
        debug_assert_eq!(rows.len(), self.slots.len());
        for ((is_dag, inst), &slot) in rows.iter().zip(&self.slots) {
            if *is_dag {
                self.dag.add(slot, inst);
            }
            let previous = &mut self.previous[slot as usize];
            if force || *previous != *inst {
                *previous = *inst;
                self.patch_tracker.push(&mut self.patches, slot, *inst);
            }
        }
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
mod tests;
