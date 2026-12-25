//! Signatures are stable query-plan keys. Each signature owns independent
//! typed pages. Static cells own complete pages, mobile actors share a pool.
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
            ticks: Vec::with_capacity(capacity),
            last: 0,
            last_added: 0,
            since: 0,
            dirty: RowMask::default(),
        }
    }
    pub(super) fn mark(&mut self, row: usize, tick: u64) {
        if tick.saturating_sub(self.since) > 512 {
            self.dirty = RowMask::default();
            self.since = tick - 1;
        }
        self.dirty.set(row, true);
        self.last = self.last.max(tick);
    }
    pub(super) fn remove(&mut self, row: usize) -> ComponentTicks {
        let old = self.ticks.swap_remove(row);
        if let Some(t) = self.ticks.get(row) {
            self.dirty.set(row, t.changed > self.since);
        }
        old
    }
    pub(super) fn changed(&self, since: u64) -> impl Iterator<Item = usize> {
        self.dirty.indices(self.ticks.len(), since < self.since)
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
            let page = &mut b.pages[dst_page];
            page.ids.push(id);
            page.active.set(new, loc.activity());
        }
        (dst_page, new)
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
            self.tables[loc.table as usize].pages[loc.page as usize]
                .active
                .set(loc.table_row as usize, activity);
        }
    }
    pub(crate) fn retire_cell(&mut self, cell: IVec3, registry: &mut EntityRegistry) {
        for table in &mut self.tables {
            table.retire(cell, registry, &mut self.changes);
        }
    }
}
impl World {
    pub fn component_page_stats(&self) -> PageStats {
        let mut stats = PageStats::default();
        for table in &self.components.tables {
            table.add_stats(&mut stats);
        }
        stats
    }
    /// Attach or replace per-page shared metadata (`ChunkFragment`) on the archetype page owning `entity`.
    pub fn set_page_fragment<F: Component>(&mut self, entity: EntityId, fragment: F) -> bool {
        let Some(loc) = self.registry.location(entity) else {
            return false;
        };
        if loc.table == 0 {
            return false;
        }
        let Some(page) = self.components.tables[loc.table as usize]
            .pages
            .get_mut(loc.page as usize)
        else {
            return false;
        };
        page.fragments.insert(TypeId::of::<F>(), Box::new(fragment));
        true
    }
    pub fn query_active<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.query_domain(crate::SimulationDomain::Any)
    }
    pub fn query_domain<T: Component>(
        &self,
        domain: crate::SimulationDomain,
    ) -> impl Iterator<Item = (EntityId, &T)> {
        let table_iter = self
            .matching_pages(TypeId::of::<T>())
            .flat_map(move |page| {
                let values = page.get::<T>().unwrap();
                page.active
                    .get(domain)
                    .indices(page.ids.len(), false)
                    .map(move |i| (page.ids[i], &values[i]))
            });
        let sparse_iter = self.sparse.set::<T>().into_iter().flat_map(move |set| {
            set.iter().filter(move |&(id, _)| {
                self.registry
                    .location(id)
                    .is_some_and(|loc| loc.activity().contains(domain))
            })
        });
        table_iter.chain(sparse_iter)
    }
    pub(super) fn matching_pages(&self, key: TypeId) -> impl Iterator<Item = &Table> {
        self.components
            .matching(key)
            .iter()
            .flat_map(|&i| self.components.tables[i].live_pages())
    }
}

impl World {
    pub fn insert_component<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            return self.insert_sparse_internal(id, value);
        }
        let Some(loc) = self.registry.location(id) else {
            return false;
        };
        let existed = self.components.tables[loc.table as usize]
            .pages
            .get(loc.page as usize)
            .and_then(|p| p.cols.get(ty))
            .is_some();

        let needs_scope = self.meta.has_hooks(ty)
            || (!existed && self.meta.has_requires(ty))
            || self
                .observers
                .has_observers(TypeId::of::<super::OnAdd<T>>())
            || self
                .observers
                .has_observers(TypeId::of::<super::OnInsert<T>>())
            || self
                .observers
                .has_observers(TypeId::of::<super::OnReplace<T>>());

        if needs_scope {
            self.begin_structural_scope();
        }
        let tick = self.components.changes.advance();
        if existed {
            if self.meta.has_hooks(ty) {
                self.run_component_hooks(id, ty, super::HookKind::OnReplace, tick);
            }
            self.emit_lifecycle_observer(super::OnReplace::<T>::new(id, tick));
        } else if self.meta.has_requires(ty) {
            self.ensure_component_requirements(id, ty);
        }

        // Re-read location in case `ensure_component_requirements` relocated the entity.
        let Some(loc) = self.registry.location(id) else {
            if needs_scope {
                self.end_structural_scope();
            }
            return false;
        };
        let c = &mut self.components;
        let from = loc.table as usize;
        if let Some(col) = c.tables[from]
            .pages
            .get_mut(loc.page as usize)
            .and_then(|p| p.cols.get_mut(ty))
        {
            c.changes.write(ty);
            col.put(loc.table_row as usize, value, tick);
        } else {
            let to = c.toggle::<T>(from, true);
            let (page, row) = c.relocate(&mut self.registry, id, to);
            c.tables[to].pages[page]
                .cols
                .get_mut(ty)
                .unwrap()
                .put(row, value, tick);
        }

        if needs_scope {
            if !existed {
                self.run_component_hooks(id, ty, super::HookKind::OnAdd, tick);
                self.emit_structural(super::StructuralEvent::ComponentAdded {
                    entity: id,
                    component: ty,
                    tick,
                });
                self.emit_lifecycle_observer(super::OnAdd::<T>::new(id, tick));
            } else {
                self.emit_structural(super::StructuralEvent::ComponentReplaced {
                    entity: id,
                    component: ty,
                    tick,
                });
            }
            self.run_component_hooks(id, ty, super::HookKind::OnInsert, tick);
            self.emit_structural(super::StructuralEvent::ComponentInserted {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(super::OnInsert::<T>::new(id, tick));
            self.end_structural_scope();
        }
        true
    }
    pub fn remove_component<T: Component>(&mut self, id: EntityId) -> Option<T> {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            return self.remove_sparse_internal::<T>(id);
        }
        let loc = self.registry.location(id)?;
        let (from, page_idx) = (loc.table as usize, loc.page as usize);
        self.components.tables[from]
            .pages
            .get(page_idx)?
            .cols
            .get(ty)?;

        let has_hook = self.meta.has_on_remove(ty);
        let has_obs = self
            .observers
            .has_observers(TypeId::of::<super::OnRemove<T>>());
        let needs_scope = has_hook || has_obs;
        let tick = self.components.changes.advance();
        if needs_scope {
            self.begin_structural_scope();
            if has_hook {
                self.run_component_hooks(id, ty, super::HookKind::OnRemove, tick);
            }
        }
        let loc = self.registry.location(id)?;
        let (from, page_idx, row) = (
            loc.table as usize,
            loc.page as usize,
            loc.table_row as usize,
        );
        let c = &mut self.components;
        let col = c.tables[from].pages.get_mut(page_idx)?.cols.get_mut(ty)?;
        let old = values_mut::<T>(&mut *col.data).swap_remove(row);
        col.remove(row);
        c.changes.remove(ty, id, tick);
        let to = c.toggle::<T>(from, false);
        c.relocate(&mut self.registry, id, to);
        if needs_scope {
            self.emit_structural(super::StructuralEvent::ComponentRemoved {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(super::OnRemove::<T>::new(id, tick));
            self.end_structural_scope();
        }
        Some(old)
    }
    pub fn component<T: Component>(&self, id: EntityId) -> Option<&T> {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            return self.sparse(id);
        }
        let loc = self.registry.location(id)?;
        self.components
            .page(loc)?
            .get::<T>()?
            .get(loc.table_row as usize)
    }
    pub fn component_mut<T: Component>(&mut self, id: EntityId) -> Option<&mut T> {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            return self.sparse_mut(id);
        }
        let loc = self.registry.location(id)?;
        let row = loc.table_row as usize;
        let c = &mut self.components;
        let col = c.tables[loc.table as usize]
            .pages
            .get_mut(loc.page as usize)?
            .cols
            .get_mut(ty)?;
        col.mark(row, c.changes.advance());
        c.changes.write(ty);
        col.ticks[row].changed = col.last;
        values_mut::<T>(&mut *col.data).get_mut(row)
    }
    pub fn query_batches<T: Component>(&self) -> impl Iterator<Item = (&[EntityId], &[T])> {
        self.matching_pages(TypeId::of::<T>())
            .map(|t| (t.ids.as_slice(), t.get::<T>().unwrap().as_slice()))
    }
    pub fn query<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        let table_iter = self
            .query_batches::<T>()
            .flat_map(|(ids, vs)| ids.iter().copied().zip(vs));
        let sparse_iter = self.query_sparse::<T>();
        table_iter.chain(sparse_iter)
    }
    pub fn query_mut<T: Component>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        let tick = self.components.changes.advance();
        self.components.changes.write(TypeId::of::<T>());
        self.components
            .tables
            .iter_mut()
            .flat_map(Archetype::live_pages_mut)
            .filter_map(move |t| {
                let col = t.cols.get_mut(TypeId::of::<T>())?;
                col.write_all(tick);
                Some(t.ids.iter().copied().zip(values_mut(&mut *col.data)))
            })
            .flatten()
    }
    fn match_tables<'a>(&'a self, keys: &[TypeId]) -> impl Iterator<Item = &'a Table> + use<'a> {
        let plan = self.components.plan(keys);
        (0..plan.len()).flat_map(move |i| self.components.tables[plan[i]].live_pages())
    }
    pub fn query2<A: Component, B: Component>(&self) -> impl Iterator<Item = (EntityId, &A, &B)> {
        self.match_tables(&[TypeId::of::<A>(), TypeId::of::<B>()])
            .filter_map(|t| {
                let (a, b) = (t.get::<A>()?, t.get::<B>()?);
                Some(
                    t.ids
                        .iter()
                        .copied()
                        .zip(a)
                        .zip(b)
                        .map(|((id, a), b)| (id, a, b)),
                )
            })
            .flatten()
    }
    pub fn query3<A: Component, B: Component, C: Component>(
        &self,
    ) -> impl Iterator<Item = (EntityId, &A, &B, &C)> {
        self.match_tables(&[TypeId::of::<A>(), TypeId::of::<B>(), TypeId::of::<C>()])
            .filter_map(|t| {
                let (a, b, c) = (t.get::<A>()?, t.get::<B>()?, t.get::<C>()?);
                Some(
                    t.ids
                        .iter()
                        .enumerate()
                        .map(move |(i, &id)| (id, &a[i], &b[i], &c[i])),
                )
            })
            .flatten()
    }
    pub fn for_each_mut_with<A: Component, B: Component>(
        &mut self,
        mut visit: impl FnMut(EntityId, &mut A, &B),
    ) {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        let tick = self.components.changes.advance();
        self.components.changes.write(TypeId::of::<A>());
        for t in self
            .components
            .tables
            .iter_mut()
            .flat_map(Archetype::live_pages_mut)
        {
            let Some([a, b]) = t.cols.pair_mut::<A, B>() else {
                continue;
            };
            a.write_all(tick);
            for ((&id, a), b) in t
                .ids
                .iter()
                .zip(values_mut(&mut *a.data))
                .zip(values(&*b.data))
            {
                visit(id, a, b);
            }
        }
    }
}

#[test]
fn wide_pages_share_one_directory_and_preserve_columns_across_transitions() -> anyhow::Result<()> {
    #[derive(Debug, PartialEq)]
    struct Field<const I: usize>(usize);

    let mut world = World::new(Default::default(), 2)?;
    let ids = world.spawn_batch((0..400).map(|i| {
        (
            EntitySpawnDesc::default(),
            (
                Field::<0>(i),
                Field::<1>(i),
                Field::<2>(i),
                Field::<3>(i),
                Field::<4>(i),
                Field::<5>(i),
            ),
        )
    }))?;
    for (i, &id) in ids.iter().enumerate() {
        world.insert_bundle(
            id,
            (
                Field::<6>(i),
                Field::<7>(i),
                Field::<8>(i),
                Field::<9>(i),
                Field::<10>(i),
                Field::<11>(i),
            ),
        );
        world.insert_bundle(
            id,
            (
                Field::<12>(i),
                Field::<13>(i),
                Field::<14>(i),
                Field::<15>(i),
                Field::<16>(i),
                Field::<17>(i),
            ),
        );
    }
    {
        let mut pages = world.matching_pages(TypeId::of::<Field<17>>());
        let first = pages.next().unwrap();
        assert_eq!(first.cols.keys.len(), 18);
        assert!(
            pages
                .next()
                .is_some_and(|page| Arc::ptr_eq(&page.cols.keys, &first.cols.keys))
        );
    }
    let since = world.change_tick();
    for (i, &id) in ids.iter().enumerate().step_by(3) {
        assert_eq!(
            world.remove_component::<Field<16>>(id),
            Some(Field::<16>(i))
        );
        world.remove_component::<Field<10>>(id);
    }
    world.for_each_mut_with::<Field<17>, Field<0>>(|_, a, b| a.0 += b.0);
    for (i, &id) in ids.iter().enumerate() {
        assert_eq!(world.component::<Field<17>>(id), Some(&Field::<17>(2 * i)));
        assert_eq!(world.component::<Field<16>>(id).is_some(), i % 3 != 0);
    }
    assert_eq!(world.query_changed::<Field<17>>(since).count(), ids.len());
    assert_eq!(world.query_changed::<Field<0>>(since).count(), 0);
    Ok(())
}
