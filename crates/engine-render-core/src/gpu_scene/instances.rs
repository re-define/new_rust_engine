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
    pub previous: Vec<GpuDrawInstance>,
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(index: u32) -> EntityId {
        EntityId::new(index, 1)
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
