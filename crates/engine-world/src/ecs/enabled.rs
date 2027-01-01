//! Optional per-column enable bits. Presence and domain activation remain independent.
//! These switches are runtime state, reset when a component is removed or re-created.
use super::*;

/// Allocate words only for columns with disabled rows. The same layout covers bounded
/// table pages and arbitrary-length packed sparse pools.
#[derive(Default)]
pub(super) struct DisabledRows(Vec<u64>);

impl DisabledRows {
    #[inline]
    pub fn contains(&self, row: usize) -> bool {
        self.0
            .get(row / 64)
            .is_some_and(|word| word & (1 << (row % 64)) != 0)
    }

    pub fn set(&mut self, row: usize, disabled: bool) {
        let word = row / 64;
        let bit = 1 << (row % 64);
        if disabled {
            if word >= self.0.len() {
                self.0.resize(word + 1, 0);
            }
            self.0[word] |= bit;
        } else if let Some(w) = self.0.get_mut(word) {
            *w &= !bit;
        }
    }

    pub fn swap_remove(&mut self, row: usize, last: usize) {
        if self.0.is_empty() {
            return;
        }
        self.set(row, self.contains(last));
        self.set(last, false);
        self.0.truncate(last.div_ceil(64));
        if self.0.capacity() > (self.0.len().saturating_mul(4)).max(64) {
            self.0.shrink_to(self.0.len().max(8));
        }
    }
}

impl World {
    /// Returns None if the entity or component is absent. Presence queries ignore enable bits.
    pub fn component_enabled<T: Component>(&self, id: EntityId) -> Option<bool> {
        let loc = self.registry.location(id)?;
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            let set = self.sparse.set::<T>()?;
            return Some(!set.disabled.contains(set.dense_index(id)?));
        }
        let column = self.components.page(loc)?.cols.get(ty)?;
        Some(!column.disabled.contains(loc.table_row as usize))
    }

    /// Flip an existing component's runtime switch without changing archetype, hooks or identity.
    /// Only actual transitions mark the row changed. Returns false for an absent component.
    pub fn set_component_enabled<T: Component>(&mut self, id: EntityId, enabled: bool) -> bool {
        let Some(previous) = self.component_enabled::<T>(id) else {
            return false;
        };
        if previous == enabled {
            return true;
        }
        let ty = TypeId::of::<T>();
        let tick = self.components.changes.advance();
        self.components.changes.write(ty);
        if let Some(set) = self.sparse.set_mut::<T>()
            && let Some(row) = set.dense_index(id)
        {
            set.disabled.set(row, !enabled);
            set.mark_range_changed(row..row + 1, tick);
        } else {
            let loc = &self.registry.locations[id.index as usize];
            let row = loc.table_row as usize;
            let col = self.components.tables[loc.table as usize].pages[loc.page as usize]
                .cols
                .get_mut(ty)
                .unwrap();
            col.disabled.set(row, !enabled);
            col.mark_range_changed(row..row + 1, tick);
        }
        true
    }

    /// Enabled components across all resident entities, independent of simulation domains.
    pub fn query_enabled<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        let ty = TypeId::of::<T>();
        let tables = self.matching_pages(ty).flat_map(move |page| {
            let disabled = &page.cols.get(ty).unwrap().disabled;
            page.ids
                .iter()
                .copied()
                .zip(page.get::<T>().unwrap())
                .enumerate()
                .filter_map(move |(row, pair)| (!disabled.contains(row)).then_some(pair))
        });
        let sparse = self.sparse.set::<T>().into_iter().flat_map(|set| {
            set.iter()
                .enumerate()
                .filter_map(move |(row, pair)| (!set.disabled.contains(row)).then_some(pair))
        });
        tables.chain(sparse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_switches_follow_swapped_rows_but_do_not_survive_removal() -> anyhow::Result<()> {
        let mut w = World::new(Default::default(), 2)?;
        w.register_component::<u64>().storage(StoragePolicy::Sparse);
        let ids = w.spawn_batch((0..70).map(|_| (Default::default(), (1u32, 2u64))))?;
        let id = ids[69];
        let loc = w.location(id).unwrap().archetype_row();
        let before = w.change_tick();
        assert!(w.set_component_enabled::<u32>(id, false));
        assert!(w.set_component_enabled::<u64>(id, false));
        assert_eq!(w.location(id).unwrap().archetype_row(), loc);
        assert_eq!(w.query_changed::<u32>(before).count(), 1);
        assert_eq!(w.query_changed::<u64>(before).count(), 1);
        let tick = w.change_tick();
        assert!(w.set_component_enabled::<u32>(id, false));
        assert!(w.set_component_enabled::<u64>(id, false));
        assert_eq!(w.change_tick(), tick);
        w.despawn(ids[0]);
        w.insert_component(id, true);
        assert_eq!(w.component_enabled::<u32>(id), Some(false));
        assert_eq!(w.component_enabled::<u64>(id), Some(false));
        assert_eq!(w.query::<u32>().count(), 69);
        assert_eq!(w.query_enabled::<u32>().count(), 68);
        assert_eq!(w.query_enabled::<u64>().count(), 68);
        w.set_component_enabled::<u32>(id, true);
        w.set_component_enabled::<u32>(ids[1], false);
        let mut sched = Schedule::default();
        let node = sched.add_page_query(
            QueryBuilder::new()
                .enabled::<u64>()
                .enabled::<u32>()
                .write::<u32>(),
            |mut page, _, _| page.write::<u32>().fill(4),
        );
        sched.set_active_only(node, false);
        sched.run(&mut w, SystemContext::default())?;
        assert_eq!(w.component::<u32>(id), Some(&1));
        assert_eq!(w.component::<u32>(ids[1]), Some(&1));
        assert_eq!(w.component::<u32>(ids[2]), Some(&4));
        w.remove_component::<u64>(id);
        assert!(!w.set_component_enabled::<u64>(id, true));
        w.insert_component(id, 9u64);
        assert_eq!(w.component_enabled::<u64>(id), Some(true));
        w.despawn(ids[1]);
        let fresh = w.spawn(Default::default())?;
        assert_eq!(fresh.index, ids[1].index);
        w.insert_component(fresh, 4u32);
        assert_eq!(w.component_enabled::<u32>(ids[1]), None);
        assert_eq!(w.component_enabled::<u32>(fresh), Some(true));
        Ok(())
    }
}
