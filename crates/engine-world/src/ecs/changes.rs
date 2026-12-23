//! Independent read cursors. Taking a mutable borrow conservatively marks a write.
//! A retained removal history allows late consumers to rebuild after overflow.
use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComponentTicks {
    pub added: u64,
    pub changed: u64,
}

#[derive(Default)]
struct Removed {
    lost_through: u64,
    entries: VecDeque<(u64, EntityId)>,
}
pub(crate) struct Changes {
    pub id: u64,
    pub(super) tick: u64,
    written: HashMap<TypeId, u64>,
    removed: HashMap<TypeId, Removed>,
}
impl Default for Changes {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            tick: 0,
            written: HashMap::new(),
            removed: Default::default(),
        }
    }
}
impl Changes {
    pub fn advance(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
    pub fn write(&mut self, ty: TypeId) {
        self.written.insert(ty, self.tick);
    }
    #[inline]
    pub(super) fn was_written_after(&self, ty: TypeId, since: u64) -> bool {
        self.written.get(&ty).is_some_and(|&t| t > since)
    }
    pub fn remove(&mut self, ty: TypeId, id: EntityId, tick: u64) {
        self.remove_batch(ty, std::slice::from_ref(&id), tick);
    }

    /// A cell retires whole pages at a single tick. Once that tick overflows
    /// the journal no consumer can use a partial list from it. Skip the rest
    /// of this tick, then resume exact deltas at the next one.
    pub fn remove_batch(&mut self, ty: TypeId, ids: &[EntityId], tick: u64) {
        const LIMIT: usize = 4096;
        let log = self.removed.entry(ty).or_default();
        if tick <= log.lost_through {
            return;
        }
        let overflow = (log.entries.len() + ids.len()).saturating_sub(LIMIT);
        if overflow > 0 {
            if ids.len() > LIMIT || log.entries[overflow - 1].0 == tick {
                log.entries.clear();
                log.lost_through = tick;
                return;
            }
            log.lost_through = log.entries[overflow - 1].0;
            log.entries.drain(..overflow);
        }
        log.entries.extend(ids.iter().map(|&id| (tick, id)));
    }
}
impl World {
    /// Query plans and change cursors are local to one world.
    pub fn world_id(&self) -> u64 {
        self.components.changes.id
    }
    pub fn change_tick(&self) -> u64 {
        self.components.changes.tick
    }
    fn changed_rows<T: Component>(
        &self,
        since: u64,
        added: bool,
    ) -> impl Iterator<Item = (EntityId, &T)> {
        let key = TypeId::of::<T>();
        let sparse_iter = self
            .sparse
            .set::<T>()
            .into_iter()
            .flat_map(move |set| super::query_typed::sparse_changed_iter(set, since, added));
        // A structural entry may introduce any column in that signature.
        // Ordinary writes affect only their own component type. Keep exact
        // row stamps as the authority after these cheap rejection tests.
        let check_writes = !added && self.components.changes.was_written_after(key, since);
        let table_iter = self
            .components
            .matching(key)
            .iter()
            .map(|&i| &self.components.tables[i])
            .filter(move |table| check_writes || table.entered > since)
            .flat_map(|table| table.live_pages())
            .filter_map(move |t| {
                let col = t.cols.get(key)?;
                if col.last <= since {
                    return None;
                }
                let vs = t.get::<T>().unwrap();
                Some(col.changed(since).filter_map(move |i| {
                    let stamp = col.ticks[i];
                    ((if added { stamp.added } else { stamp.changed }) > since)
                        .then_some((t.ids[i], &vs[i]))
                }))
            })
            .flatten();
        table_iter.chain(sparse_iter)
    }
    pub fn query_changed<T: Component>(&self, since: u64) -> impl Iterator<Item = (EntityId, &T)> {
        self.changed_rows(since, false)
    }
    pub fn query_added<T: Component>(&self, since: u64) -> impl Iterator<Item = (EntityId, &T)> {
        self.changed_rows(since, true)
    }
    /// None indicates a missed removal. Rebuild the projection and restart at change_tick().
    pub fn removed_since<T: Component>(
        &self,
        since: u64,
    ) -> Option<impl Iterator<Item = EntityId> + '_> {
        let log = self.components.changes.removed.get(&TypeId::of::<T>());
        if log.is_some_and(|r| since < r.lost_through) {
            return None;
        }
        Some(log.into_iter().flat_map(move |r| {
            let start = r.entries.partition_point(|&(t, _)| t <= since);
            r.entries.range(start..).map(|&(_, id)| id)
        }))
    }

    /// True if any component of type `T` was removed after `tick` or if the removal journal overflowed.
    pub fn has_removed_since<T: 'static>(&self, tick: u64) -> bool {
        let Some(log) = self.components.changes.removed.get(&TypeId::of::<T>()) else {
            return false;
        };
        tick < log.lost_through || log.entries.back().is_some_and(|&(t, _)| t > tick)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_pages_keep_whole_deltas_after_overflow() -> anyhow::Result<()> {
        let mut world = World::new(Default::default(), 1)?;
        let key = TypeId::of::<u32>();
        let rows: Vec<_> = (0..5000).map(|i| EntityId::new(i, 1)).collect();
        let a = world.components.changes.advance();
        world.components.changes.remove_batch(key, &rows[..128], a);
        let b = world.components.changes.advance();
        for page in rows[..4096].chunks(256) {
            world.components.changes.remove_batch(key, page, b);
        }
        assert!(world.removed_since::<u32>(0).is_none());
        assert_eq!(
            world.removed_since::<u32>(a).unwrap().collect::<Vec<_>>(),
            rows[..4096]
        );
        world
            .components
            .changes
            .remove_batch(key, &rows[4096..4097], b);
        world.components.changes.remove_batch(key, &rows[4097..], b);
        assert!(world.removed_since::<u32>(a).is_none());
        assert_eq!(world.removed_since::<u32>(b).unwrap().count(), 0);
        let c = world.components.changes.advance();
        world.components.changes.remove(key, rows[9], c);
        assert_eq!(
            world.removed_since::<u32>(b).unwrap().collect::<Vec<_>>(),
            [rows[9]]
        );
        let d = world.components.changes.advance();
        world.components.changes.remove_batch(key, &rows, d);
        assert!(world.removed_since::<u32>(c).is_none());
        assert!(world.has_removed_since::<u32>(c));
        assert_eq!(world.removed_since::<u32>(d).unwrap().count(), 0);
        assert!(!world.has_removed_since::<u32>(d));
        Ok(())
    }
}
