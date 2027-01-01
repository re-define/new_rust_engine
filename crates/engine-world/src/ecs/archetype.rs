//! Signatures are stable query-plan keys. Each signature owns independent
//! typed pages. Static cells own complete pages, mobile actors share a pool.
#[cfg(test)]
mod tests;
mod world_ops;

use super::changes::{Changes, ComponentTicks};
use super::pages::{Archetype, PageStats, RowMask};
use super::*;
use crate::world::{EntityLocation, EntityRegistry};
use glam::IVec3;
use std::sync::{Arc, RwLock};

pub(super) trait Column: Any + Send + Sync {
    fn clear_rows(&mut self);
    fn transfer(&mut self, row: usize, to: &mut dyn Column);
    fn erase(&mut self, row: usize);
}
pub(super) fn values<T: Component>(col: &dyn Column) -> &Vec<T> {
    (col as &dyn Any).downcast_ref().unwrap()
}
pub(super) fn values_mut<T: Component>(col: &mut dyn Column) -> &mut Vec<T> {
    (col as &mut dyn Any).downcast_mut().unwrap()
}
impl<T: Component> Column for Vec<T> {
    fn clear_rows(&mut self) {
        self.clear();
    }
    fn transfer(&mut self, row: usize, to: &mut dyn Column) {
        values_mut::<T>(to).push(self.swap_remove(row));
    }
    fn erase(&mut self, row: usize) {
        self.swap_remove(row);
    }
}

pub(super) struct Packed {
    pub data: Box<dyn Column>,
    pub disabled: enabled::DisabledRows,
    pub ticks: Vec<ComponentTicks>,
    pub last: u64,
    /// High-water tick at which any row on this page was added (`ComponentTicks::added`).
    pub last_added: u64,
    // Row mask is a fast path for recent readers. Older readers fall back to stamps.
    dirty: RowMask,
    since: u64,
}
impl Packed {
    pub(super) fn new(data: Box<dyn Column>, capacity: usize) -> Self {
        Self {
            data,
            disabled: Default::default(),
            ticks: Vec::with_capacity(capacity),
            last: 0,
            last_added: 0,
            since: 0,
            dirty: RowMask::default(),
        }
    }
    pub(super) fn reset(&mut self) {
        self.data.clear_rows();
        self.disabled = Default::default();
        self.ticks.clear();
        self.last = 0;
        self.last_added = 0;
        self.dirty = RowMask::default();
        self.since = 0;
    }
    pub(super) fn publish(&mut self, rows: usize, tick: u64) {
        debug_assert!(self.ticks.is_empty());
        self.ticks.resize(
            rows,
            ComponentTicks {
                added: tick,
                changed: tick,
            },
        );
        self.last = tick;
        self.last_added = tick;
        self.since = tick - 1;
        self.dirty = RowMask::all();
    }
    fn prepare_dirty(&mut self, tick: u64) {
        if tick.saturating_sub(self.since) > 512 {
            self.dirty = RowMask::default();
            self.since = tick - 1;
        }
    }
    pub(super) fn mark(&mut self, row: usize, tick: u64) {
        self.prepare_dirty(tick);
        self.dirty.set(row, true);
        self.last = self.last.max(tick);
    }
    fn tracked_values_mut<T: Component>(&mut self, tick: u64) -> impl Iterator<Item = &mut T> {
        self.prepare_dirty(tick);
        let Self {
            data,
            ticks,
            last,
            dirty,
            ..
        } = self;
        values_mut::<T>(&mut **data)
            .iter_mut()
            .zip(ticks)
            .enumerate()
            .map(move |(row, (value, stamp))| {
                dirty.set(row, true);
                stamp.changed = tick;
                *last = tick;
                value
            })
    }
    pub(super) fn remove(&mut self, row: usize) -> ComponentTicks {
        let old = self.ticks.swap_remove(row);
        self.disabled.swap_remove(row, self.ticks.len());
        if let Some(t) = self.ticks.get(row) {
            self.dirty.set(row, t.changed > self.since);
        }
        old
    }
    pub(super) fn changed(&self, since: u64) -> impl Iterator<Item = usize> {
        self.dirty.indices(self.ticks.len(), since < self.since)
    }
    pub(super) fn mark_range_changed(&mut self, rows: std::ops::Range<usize>, tick: u64) {
        if rows.start == 0 && rows.end == self.ticks.len() {
            return self.write_all(tick);
        }
        for row in rows {
            self.ticks[row].changed = tick;
            self.mark(row, tick);
        }
    }
    pub fn write_active(&mut self, tick: u64, active: &RowMask) {
        if active.full(self.ticks.len()) {
            self.write_all(tick);
            return;
        }
        for row in active.indices(self.ticks.len(), false) {
            self.ticks[row].changed = tick;
            self.mark(row, tick);
        }
    }
    pub fn write_all(&mut self, tick: u64) {
        self.last = tick;
        self.since = tick - 1;
        self.dirty = RowMask::all();
        for t in &mut self.ticks {
            t.changed = tick;
        }
    }
    pub fn put<T: Component>(&mut self, row: usize, value: T, tick: u64) {
        let v = values_mut::<T>(&mut *self.data);
        if row == v.len() {
            v.push(value);
            self.ticks.push(ComponentTicks {
                added: tick,
                changed: tick,
            });
            self.last_added = self.last_added.max(tick);
        } else {
            v[row] = value;
            self.ticks[row].changed = tick;
        }
        self.mark(row, tick);
    }
}

/// All pages of a signature share the same sorted directory. Metadata for
/// each live column occupies one dense slot, independent of hash capacity.
#[derive(Default)]
pub(super) struct Columns {
    pub keys: Arc<[TypeId]>,
    pub data: Box<[Packed]>,
}
impl Columns {
    #[inline]
    fn position(&self, key: TypeId) -> Option<usize> {
        if self.keys.len() <= 16 {
            self.keys.iter().position(|&ty| ty == key)
        } else {
            self.keys.binary_search(&key).ok()
        }
    }
    pub fn get(&self, key: TypeId) -> Option<&Packed> {
        self.data.get(self.position(key)?)
    }
    pub fn get_mut(&mut self, key: TypeId) -> Option<&mut Packed> {
        self.data.get_mut(self.position(key)?)
    }
    pub fn pair_mut<A: Component, B: Component>(&mut self) -> Option<[&mut Packed; 2]> {
        let a = self.position(TypeId::of::<A>())?;
        let b = self.position(TypeId::of::<B>())?;
        self.data.get_disjoint_mut([a, b]).ok()
    }
    pub fn pair_with_mut<A: Component, B: Component, C: Component>(
        &mut self,
    ) -> Option<(&mut Packed, &mut Packed, Option<&mut Packed>)> {
        let a = self.position(TypeId::of::<A>())?;
        let b = self.position(TypeId::of::<B>())?;
        if let Some(c) = self.position(TypeId::of::<C>()) {
            let [l, r, extra] = self.data.get_disjoint_mut([a, b, c]).ok()?;
            Some((l, r, Some(extra)))
        } else {
            let [l, r] = self.data.get_disjoint_mut([a, b]).ok()?;
            Some((l, r, None))
        }
    }
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (TypeId, &mut Packed)> {
        self.keys.iter().copied().zip(&mut self.data)
    }
}

/// Multi-word lock-free contention tracker supporting up to 256 non-aliasing system slot bits
/// plus an exact atomic active-worker counter for regions exceeding 256 systems.
#[derive(Default)]
pub(super) struct PageContentionMask {
    words: [std::sync::atomic::AtomicU64; 4],
    active: std::sync::atomic::AtomicU32,
}

impl PageContentionMask {
    #[inline]
    pub fn enter(&self, slot: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.active.fetch_add(1, Relaxed);
        if slot < 256 {
            self.words[slot >> 6].fetch_or(1u64 << (slot & 63), Relaxed);
        }
    }

    #[inline]
    pub fn leave(&self, slot: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        if slot < 256 {
            self.words[slot >> 6].fetch_and(!(1u64 << (slot & 63)), Relaxed);
        }
        self.active.fetch_sub(1, Relaxed);
    }

    #[inline]
    pub fn reset(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        for w in &self.words {
            w.store(0, Relaxed);
        }
        self.active.store(0, Relaxed);
    }

    #[inline]
    pub fn words(&self) -> [u64; 4] {
        use std::sync::atomic::Ordering::Relaxed;
        [
            self.words[0].load(Relaxed),
            self.words[1].load(Relaxed),
            self.words[2].load(Relaxed),
            self.words[3].load(Relaxed),
        ]
    }

    #[inline]
    pub fn active_count(&self) -> u32 {
        self.active.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Collapsed non-zero summary mask for diagnostics (non-zero whenever any worker is active).
    #[inline]
    pub fn summary_u64(&self) -> u64 {
        let [w0, w1, w2, w3] = self.words();
        let combined = w0 | w1 | w2 | w3;
        if combined != 0 {
            combined
        } else {
            u64::from(self.active_count() != 0)
        }
    }
}

#[derive(Default)]
pub(super) struct Table {
    pub owner: Option<IVec3>,
    pub active: super::pages::ActivityMasks,
    pub ids: Vec<EntityId>,
    pub cols: Columns,
    /// Per-page shared metadata fragments (UE 5.10 Mass `FMassChunkFragment` analogue).
    pub fragments: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    /// Per-page multi-word atomic contention tracker for concurrent wave-free DAG accesses.
    pub contention_mask: PageContentionMask,
}
impl Table {
    pub fn get<T: Component>(&self) -> Option<&Vec<T>> {
        Some(values(&*self.cols.get(TypeId::of::<T>())?.data))
    }
    pub(super) fn remove_id(&mut self, row: usize, registry: &mut EntityRegistry) {
        let id = self.ids.swap_remove(row);
        let last = self.ids.len();
        self.active.swap_remove(row, last);
        let loc = &mut registry.locations[id.index as usize];
        loc.table = 0;
        loc.page = 0;
        loc.table_row = 0;
        if let Some(last) = self.ids.get(row) {
            registry.locations[last.index as usize].table_row = row as u16;
        }
    }
}

pub(super) type ColumnSpec = (TypeId, fn(usize) -> Box<dyn Column>, usize);
pub(super) fn spec<T: Component>() -> ColumnSpec {
    (
        TypeId::of::<T>(),
        |capacity| Box::new(Vec::<T>::with_capacity(capacity)),
        std::mem::size_of::<T>(),
    )
}
type QueryPlans = RwLock<HashMap<Vec<TypeId>, Arc<[usize]>>>;
pub(crate) struct Components {
    pub(super) tables: Vec<Archetype>,
    pub(crate) changes: Changes,
    pub(super) spawn_tables: [usize; 128],
    signatures: HashMap<Vec<TypeId>, usize>,
    edges: HashMap<(usize, TypeId), usize>,
    pub(super) bundle_targets: HashMap<(usize, TypeId), bundle::BundleTarget>,
    index: HashMap<TypeId, Vec<usize>>,
    plans: QueryPlans,
    pub(super) selection: Vec<super::select::Row>,
}
impl Default for Components {
    fn default() -> Self {
        Self {
            tables: vec![Archetype::new(vec![])],
            changes: Changes::default(),
            spawn_tables: [0; 128],
            signatures: HashMap::from([(vec![], 0)]),
            edges: HashMap::new(),
            bundle_targets: HashMap::new(),
            index: HashMap::new(),
            plans: RwLock::default(),
            selection: Vec::new(),
        }
    }
}
impl Components {
    pub fn matching(&self, key: TypeId) -> &[usize] {
        self.index.get(&key).map_or(&[], Vec::as_slice)
    }
    pub fn plan(&self, keys: &[TypeId]) -> Arc<[usize]> {
        if keys.is_empty() {
            return Arc::default();
        }
        if let Some(hit) = self.plans.read().unwrap().get(keys) {
            return hit.clone();
        }
        let smallest = keys
            .iter()
            .map(|&k| self.matching(k))
            .min_by_key(|l| l.len())
            .unwrap();
        let matches: Arc<[_]> = smallest
            .iter()
            .copied()
            .filter(|&i| keys.iter().all(|k| self.tables[i].has(*k)))
            .collect();
        self.plans
            .write()
            .unwrap()
            .insert(keys.to_vec(), matches.clone());
        matches
    }
    pub fn plan_filtered(&self, required: &[TypeId], without: &[TypeId]) -> Arc<[usize]> {
        let base = self.plan(required);
        if without.is_empty() || base.is_empty() {
            return base;
        }
        base.iter()
            .copied()
            .filter(|&i| !without.iter().any(|&ty| self.tables[i].has(ty)))
            .collect()
    }
    pub(super) fn target(
        &mut self,
        from: usize,
        add: &[ColumnSpec],
        remove: Option<TypeId>,
    ) -> usize {
        let mut layout: Vec<_> = self.tables[from]
            .layout
            .iter()
            .copied()
            .filter(|s| Some(s.0) != remove)
            .chain(add.iter().copied())
            .collect();
        layout.sort_unstable_by_key(|s| s.0);
        layout.dedup_by_key(|s| s.0);
        let sig: Vec<_> = layout.iter().map(|s| s.0).collect();
        if let Some(&to) = self.signatures.get(&sig) {
            return to;
        }
        let to = self.tables.len();
        for &ty in &sig {
            self.index.entry(ty).or_default().push(to);
        }
        self.tables.push(Archetype::new(layout));
        self.signatures.insert(sig, to);
        self.plans.get_mut().unwrap().clear();
        to
    }
    fn toggle<T: Component>(&mut self, from: usize, add: bool) -> usize {
        let ty = TypeId::of::<T>();
        if let Some(&to) = self.edges.get(&(from, ty)) {
            return to;
        }
        let to = if add {
            self.target(from, &[spec::<T>()], None)
        } else {
            self.target(from, &[], Some(ty))
        };
        self.edges.insert((from, ty), to);
        self.edges.insert((to, ty), from);
        to
    }
    // Transfer common columns and their original change stamps together.
    // The caller consumes removed values first and fills newly added columns next.
    pub fn relocate(
        &mut self,
        registry: &mut EntityRegistry,
        id: EntityId,
        to: usize,
    ) -> (usize, usize) {
        let loc = registry.locations[id.index as usize];
        let (from, page, row) = (
            loc.table as usize,
            loc.page as usize,
            loc.table_row as usize,
        );
        if from == to {
            return (page, row);
        }
        let [a, b] = self.tables.get_disjoint_mut([from, to]).unwrap();
        b.entered = self.changes.tick;
        let (dst_page, new) = if to != 0 { b.allocate(&loc) } else { (0, 0) };
        if from != 0 {
            if to != 0 {
                for (key, col) in a.pages[page].cols.iter_mut() {
                    if let Some(dst) = b.pages[dst_page].cols.get_mut(key) {
                        col.data.transfer(row, &mut *dst.data);
                        if col.disabled.contains(row) {
                            dst.disabled.set(new, true);
                        }
                        let ticks = col.remove(row);
                        dst.mark(new, ticks.changed);
                        dst.last_added = dst.last_added.max(ticks.added);
                        dst.ticks.push(ticks);
                    }
                }
            }
            a.remove_id(&loc, registry);
        }
        if to != 0 {
            let target = &mut registry.locations[id.index as usize];
            target.table = u16::try_from(to).expect("archetype count fits in u16");
            target.page = dst_page as u32;
            target.table_row = new as u16;
            b.pages[dst_page].ids.push(id);
            b.set_activity(dst_page, new, loc.activity());
        }
        (dst_page, new)
    }
    pub(crate) fn has_page_fragments(&self, loc: &EntityLocation) -> bool {
        self.page(loc)
            .is_some_and(|page| !page.fragments.is_empty())
    }

    pub(crate) fn entity_component_types(
        &self,
        id: EntityId,
        registry: &EntityRegistry,
    ) -> &[TypeId] {
        let Some(loc) = registry.location(id) else {
            return &[];
        };
        if loc.table == 0 {
            return &[];
        }
        self.tables[loc.table as usize]
            .pages
            .get(loc.page as usize)
            .map_or(&[], |p| &p.cols.keys)
    }
    pub(crate) fn clear_entity(&mut self, id: EntityId, registry: &mut EntityRegistry) {
        let loc = registry.locations[id.index as usize];
        if loc.table == 0 {
            return;
        }
        let a = &mut self.tables[loc.table as usize];
        let row = loc.table_row as usize;
        let tick = self.changes.advance();
        for (ty, c) in a.pages[loc.page as usize].cols.iter_mut() {
            c.data.erase(row);
            c.remove(row);
            self.changes.remove(ty, id, tick);
        }
        a.remove_id(&loc, registry);
    }
    pub(super) fn page(&self, loc: &EntityLocation) -> Option<&Table> {
        self.tables[loc.table as usize].pages.get(loc.page as usize)
    }
    pub(crate) fn set_active(&mut self, loc: &mut EntityLocation, activity: crate::SystemActivity) {
        let changed = loc.activity() != activity;
        loc.set_activity(activity);
        if !changed {
            return;
        }
        if loc.table != 0 {
            self.tables[loc.table as usize].set_activity(
                loc.page as usize,
                loc.table_row as usize,
                activity,
            );
        }
    }
    pub(crate) fn retire_cell(&mut self, cell: IVec3, registry: &mut EntityRegistry) {
        for table in &mut self.tables {
            table.retire(cell, registry, &mut self.changes);
        }
    }
}
