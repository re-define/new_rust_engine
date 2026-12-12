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
pub(super) struct Changes {
    pub id: u64,
    tick: u64,
    removed: HashMap<TypeId, Removed>,
}
impl Default for Changes {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            tick: 0,
            removed: Default::default(),
        }
    }
}
impl Changes {
    pub fn advance(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
    pub fn remove(&mut self, ty: TypeId, id: EntityId, tick: u64) {
        let log = self.removed.entry(ty).or_default();
        if log.entries.len() == 4096 {
            log.lost_through = log.entries.pop_front().unwrap().0;
        }
        log.entries.push_back((tick, id));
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
    pub fn component_ticks<T: Component>(&self, id: EntityId) -> Option<ComponentTicks> {
        let loc = self.location(id)?;
        let col = self.components.tables[loc.table as usize]
            .cols
            .get(&TypeId::of::<T>())?;
        Some(col.ticks[loc.table_row as usize])
    }
    fn changed_rows<T: Component>(
        &self,
        since: u64,
        added: bool,
    ) -> impl Iterator<Item = (EntityId, &T)> {
        let key = TypeId::of::<T>();
        self.components
            .matching(key)
            .iter()
            .filter_map(move |&i| {
                let t = &self.components.tables[i];
                let col = &t.cols[&key];
                if col.last <= since {
                    return None;
                }
                Some(
                    t.ids
                        .iter()
                        .copied()
                        .zip(t.get::<T>().unwrap())
                        .zip(&col.ticks)
                        .filter_map(move |(item, t)| {
                            ((if added { t.added } else { t.changed }) > since).then_some(item)
                        }),
                )
            })
            .flatten()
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
}
