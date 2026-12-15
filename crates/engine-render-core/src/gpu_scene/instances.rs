//! Pack only the instances that survived asset resolution. A full-capacity
//! cell swap never needs temporary GPU slots for both generations.
use super::{DrawIndexedIndirectCmd, GpuDrawInstance, GpuInstancePatch, GpuPrevModel};
use crate::snapshot::FrameColumn;
use anyhow::{Result, ensure};
use engine_core::EntityId;

/// Neither a physical GPU slot nor an assembly table offset identifies a
/// surface. Include the geometry upload revision so replacing a mesh at an
/// unchanged AssetId invalidates visibility history and the shadow cache.
pub(super) fn history_key(id: EntityId, revision: u32) -> u32 {
    id.index ^ id.generation.wrapping_mul(0x9e37_79b9) ^ revision.wrapping_mul(0x85eb_ca6b)
}

#[derive(Default)]
pub(super) struct Instances {
    current: FrameColumn<u32>,
    next: FrameColumn<u32>,
    occupied: Vec<bool>,
    pub slots: Vec<u32>,
    pub dag: DagOrder,
    pub previous: Vec<GpuDrawInstance>,
    pub groups: Vec<u32>,
    pub blocks: super::blocks::Blocks,
    pub patches: Vec<GpuInstancePatch>,
    pub motion: Vec<GpuPrevModel>,
    pub indirect: Vec<DrawIndexedIndirectCmd>,
}
impl Instances {
    /// Keep every surviving slot inside the new prefix. Only incoming rows
    /// and survivors beyond the end need a new address. The previous GPU
    /// value is indexed by destination slot, never by an old entity handle.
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
        self.occupied.clear();
        self.occupied.resize(n, false);
        self.slots.clear();
        self.slots.reserve(n);
        let mut changed = self.current.len() != n;
        for id in ids.clone() {
            let old = self.current.get(&id).copied().filter(|&i| (i as usize) < n);
            if let Some(i) = old {
                let used = &mut self.occupied[i as usize];
                ensure!(!*used, "duplicate render entity {id:?}");
                *used = true;
                self.slots.push(i);
            } else {
                self.slots.push(u32::MAX);
                changed = true;
            }
        }
        if changed {
            self.next.clear();
            let mut free = self
                .occupied
                .iter()
                .enumerate()
                .filter_map(|(i, used)| (!used).then_some(i as u32));
            for (slot, id) in self.slots.iter_mut().zip(ids) {
                if *slot == u32::MAX {
                    *slot = free
                        .next()
                        .expect("unassigned rows and vacant slots have equal length");
                }
                self.next.insert(id, *slot);
            }
            ensure!(
                self.next.len() == n,
                "render snapshot contains a duplicate, invalid or recycled entity"
            );
            std::mem::swap(&mut self.current, &mut self.next);
        }
        self.patches.clear();
        self.motion.clear();
        self.indirect.clear();
        self.dag.begin();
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
}

#[derive(Clone, Copy)]
enum SlotStatus {
    Retired,
    Stable,
    Moved,
}

impl DagOrder {
    fn begin(&mut self) {
        self.count = 0;
        self.updates.clear();
        self.status.fill(SlotStatus::Retired);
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
        let class = if inst.assembly_transform_count > 0 {
            2u64
        } else {
            u64::from(inst.skin_offset != u32::MAX || inst.prev_model_idx != u32::MAX)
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
        self.count += range.len();
        self.status[range].fill(SlotStatus::Stable);
    }
    pub fn finish(&mut self) -> &[u32] {
        if self.updates.is_empty() && self.count == self.slots.len() {
            return &self.slots;
        }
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
        &self.slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(index: u32) -> EntityId {
        EntityId::new(index, 1)
    }
    #[test]
    fn spatial_order_tracks_streaming_slots_motion_and_draw_class() {
        let mut order = DagOrder::default();
        let rigid = |x: f32| GpuDrawInstance {
            skin_offset: u32::MAX,
            prev_model_idx: u32::MAX,
            bounds_sphere: [x, 0., 0., 1.],
            ..Default::default()
        };
        let skinned = GpuDrawInstance {
            skin_offset: 0,
            ..rigid(-35.)
        };
        let assembly = GpuDrawInstance {
            assembly_transform_count: 3,
            ..rigid(-43.)
        };
        order.begin();
        for (slot, row) in [(8, rigid(9.)), (2, rigid(-1.)), (7, assembly), (4, skinned)] {
            order.add(slot, &row);
        }
        assert_eq!(order.finish(), &[2, 8, 4, 7]);
        order.begin();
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
        order.begin();
        for (slot, row) in [
            (8, rigid(-12.)),
            (2, rigid(-3.)),
            (1, skinned),
            (4, rigid(9.)),
        ] {
            order.add(slot, &row);
        }
        assert_eq!(order.finish(), &[8, 2, 4, 1]);
        order.begin();
        order.add(8, &rigid(-12.));
        assert_eq!(order.finish(), &[8]);
        order.begin();
        assert!(order.finish().is_empty());
    }

    #[test]
    fn spatial_merge_matches_full_sort_during_reorder_and_slot_reuse() {
        let mut order = DagOrder::default();
        for frame in 0..128 {
            order.begin();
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
                    prev_model_idx: if moving { 0 } else { u32::MAX },
                    bounds_sphere: [x, 0., z, 1.],
                    ..Default::default()
                };
                order.add(slot, &inst);
                expected.push((
                    moving,
                    DagOrder::spread(x) | (DagOrder::spread(z) << 1),
                    slot,
                ));
            }
            expected.sort_unstable();
            assert!(
                order
                    .finish()
                    .iter()
                    .copied()
                    .eq(expected.iter().map(|x| x.2))
            );
        }
    }

    #[test]
    fn caster_identity_survives_compaction_but_not_rebinding() -> Result<()> {
        let mut cache = Instances::default();
        let caster = id(12);
        let key = history_key(caster, 7);
        cache.assign([id(7), caster].into_iter(), 2)?;
        assert_eq!(cache.current.get(&caster), Some(&1));
        cache.assign([caster].into_iter(), 2)?;
        assert_eq!(cache.current.get(&caster), Some(&0));
        assert_eq!(history_key(caster, 7), key);
        assert_ne!(history_key(caster, 8), key);
        assert_ne!(history_key(EntityId::new(12, 2), 7), key);
        Ok(())
    }

    #[test]
    fn full_cell_swap_keeps_survivors_without_temporary_slots() -> Result<()> {
        let mut cache = Instances::default();
        cache.assign((0..4).map(id), 4)?;
        assert_eq!(cache.slots, [0, 1, 2, 3]);
        cache.assign([id(8), id(3), id(10), id(1)].into_iter(), 4)?;
        assert_eq!(cache.slots, [0, 3, 2, 1]);
        cache.assign([id(3), id(1)].into_iter(), 4)?;
        assert_eq!(cache.slots, [0, 1]);
        cache.assign([id(1), id(3)].into_iter(), 4)?;
        assert_eq!(cache.slots, [1, 0]);
        let replacement = EntityId::new(1, 2);
        cache.assign([replacement, id(7)].into_iter(), 4)?;
        assert_eq!(cache.slots, [0, 1]);
        assert!(cache.current.get(&id(1)).is_none());
        assert!(cache.assign((0..5).map(id), 4).is_err());
        assert!(cache.assign([replacement, id(1)].into_iter(), 4).is_err());
        assert!(cache.assign([id(7), id(7)].into_iter(), 4).is_err());
        cache.assign([id(7), replacement].into_iter(), 4)?;
        assert_eq!(cache.slots, [1, 0]);
        cache.assign(std::iter::empty(), 4)?;
        assert!(cache.current.is_empty());
        Ok(())
    }
    #[test]
    fn dense_slots_survive_arbitrary_streaming_order() -> Result<()> {
        let mut cache = Instances::default();
        let mut last = std::collections::HashMap::new();
        let mut seed = 41u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        let mut actors: Vec<_> = (0..96).map(|i| id(i * 257)).collect();
        for _ in 0..1000 {
            let n = next() as usize % 97;
            for i in 0..n {
                let j = next() as usize % 96;
                actors.swap(i, j);
                if next() % 16 == 0 {
                    actors[i].generation += 1;
                }
            }
            cache.assign(actors[..n].iter().copied(), 96)?;
            let mut slots = cache.slots.clone();
            slots.sort_unstable();
            assert!(slots.into_iter().eq(0..n as u32));
            for (&id, &slot) in actors.iter().zip(&cache.slots) {
                if let Some(&old) = last.get(&id)
                    && old < n as u32
                {
                    assert_eq!(old, slot);
                }
                assert_eq!(cache.current.get(&id), Some(&slot));
            }
            last.clear();
            last.extend(actors.iter().copied().zip(cache.slots.iter().copied()));
        }
        Ok(())
    }
}
