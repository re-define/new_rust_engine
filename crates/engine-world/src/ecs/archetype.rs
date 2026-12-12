//! One dense Vec per optional component type in a signature. Table zero is
//! virtual: entities that only have spatial columns never allocate a row.
use super::changes::{Changes, ComponentTicks};
use super::*;
use crate::world::EntityRegistry;
use std::sync::{Arc, RwLock};

pub(super) trait Column: Any + Send + Sync {
    fn empty(&self) -> Box<dyn Column>;
    fn reserve_rows(&mut self, n: usize);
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
    fn empty(&self) -> Box<dyn Column> {
        Box::new(Vec::<T>::new())
    }
    fn reserve_rows(&mut self, n: usize) {
        self.reserve(n);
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
}
impl Packed {
    fn new(data: Box<dyn Column>) -> Self {
        Self {
            data,
            ticks: Vec::new(),
            last: 0,
        }
    }
    pub fn write_all(&mut self, tick: u64) {
        self.last = tick;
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
        } else {
            v[row] = value;
            self.ticks[row].changed = tick;
        }
        self.last = tick;
    }
}

#[derive(Default)]
pub(super) struct Table {
    pub ids: Vec<EntityId>,
    pub cols: HashMap<TypeId, Packed>,
}
impl Table {
    pub fn get<T: Component>(&self) -> Option<&Vec<T>> {
        Some(values(&*self.cols.get(&TypeId::of::<T>())?.data))
    }
    pub fn reserve(&mut self, n: usize) {
        self.ids.reserve(n);
        for c in self.cols.values_mut() {
            c.data.reserve_rows(n);
            c.ticks.reserve(n);
        }
    }
    fn remove_id(&mut self, row: usize, registry: &mut EntityRegistry) {
        let id = self.ids.swap_remove(row);
        let loc = &mut registry.locations[id.index as usize];
        loc.table = 0;
        loc.table_row = 0;
        if let Some(last) = self.ids.get(row) {
            registry.locations[last.index as usize].table_row = row as u32;
        }
    }
}

pub(super) type ColumnSpec = (TypeId, fn() -> Box<dyn Column>);
pub(super) fn spec<T: Component>() -> ColumnSpec {
    (TypeId::of::<T>(), || Box::new(Vec::<T>::new()))
}
type QueryPlans = RwLock<HashMap<Vec<TypeId>, Arc<[usize]>>>;
pub(crate) struct Components {
    pub(super) tables: Vec<Table>,
    pub(super) changes: Changes,
    signatures: HashMap<Vec<TypeId>, usize>,
    edges: HashMap<(usize, TypeId), usize>,
    index: HashMap<TypeId, Vec<usize>>,
    plans: QueryPlans,
}
impl Default for Components {
    fn default() -> Self {
        Self {
            tables: vec![Table::default()],
            changes: Changes::default(),
            signatures: HashMap::from([(vec![], 0)]),
            edges: HashMap::new(),
            index: HashMap::new(),
            plans: RwLock::default(),
        }
    }
}
impl Components {
    pub fn matching(&self, key: TypeId) -> &[usize] {
        self.index.get(&key).map_or(&[], Vec::as_slice)
    }
    pub fn plan(&self, keys: &[TypeId]) -> Arc<[usize]> {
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
            .filter(|&i| keys.iter().all(|k| self.tables[i].cols.contains_key(k)))
            .collect();
        self.plans
            .write()
            .unwrap()
            .insert(keys.to_vec(), matches.clone());
        matches
    }
    pub(super) fn target(
        &mut self,
        from: usize,
        add: &[ColumnSpec],
        remove: Option<TypeId>,
    ) -> usize {
        let mut sig: Vec<_> = self.tables[from]
            .cols
            .keys()
            .copied()
            .filter(|t| Some(*t) != remove)
            .chain(add.iter().map(|x| x.0))
            .collect();
        sig.sort_unstable();
        sig.dedup();
        if let Some(&to) = self.signatures.get(&sig) {
            return to;
        }
        let to = self.tables.len();
        let mut cols = HashMap::with_capacity(sig.len());
        for &ty in &sig {
            let data = match self.tables[from].cols.get(&ty) {
                Some(c) => c.data.empty(),
                None => add.iter().find(|s| s.0 == ty).unwrap().1(),
            };
            cols.insert(ty, Packed::new(data));
            self.index.entry(ty).or_default().push(to);
        }
        self.tables.push(Table { ids: vec![], cols });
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
    pub fn relocate(&mut self, registry: &mut EntityRegistry, id: EntityId, to: usize) -> usize {
        let loc = &registry.locations[id.index as usize];
        let from = loc.table as usize;
        let row = loc.table_row as usize;
        if from == to {
            return row;
        }
        let [a, b] = self.tables.get_disjoint_mut([from, to]).unwrap();
        if from != 0 {
            for (key, col) in &mut a.cols {
                if let Some(dst) = b.cols.get_mut(key) {
                    col.data.transfer(row, &mut *dst.data);
                    let ticks = col.ticks.swap_remove(row);
                    dst.last = dst.last.max(ticks.changed);
                    dst.ticks.push(ticks);
                }
            }
            a.remove_id(row, registry);
        }
        let new = b.ids.len();
        if to != 0 {
            let loc = &mut registry.locations[id.index as usize];
            loc.table = to as u32;
            loc.table_row = new as u32;
            b.ids.push(id);
        }
        new
    }
    pub(crate) fn clear_entity(&mut self, id: EntityId, registry: &mut EntityRegistry) {
        let loc = &registry.locations[id.index as usize];
        if loc.table == 0 {
            return;
        }
        let t = &mut self.tables[loc.table as usize];
        let row = loc.table_row as usize;
        let tick = self.changes.advance();
        for (&ty, c) in &mut t.cols {
            c.data.erase(row);
            c.ticks.swap_remove(row);
            self.changes.remove(ty, id, tick);
        }
        t.remove_id(row, registry);
    }
}

impl World {
    pub fn insert_component<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        let Some(loc) = self.registry.location(id) else {
            return false;
        };
        let c = &mut self.components;
        let from = loc.table as usize;
        let ty = TypeId::of::<T>();
        let tick = c.changes.advance();
        if let Some(col) = c.tables[from].cols.get_mut(&ty) {
            col.put(loc.table_row as usize, value, tick);
        } else {
            let to = c.toggle::<T>(from, true);
            let row = c.relocate(&mut self.registry, id, to);
            c.tables[to]
                .cols
                .get_mut(&ty)
                .unwrap()
                .put(row, value, tick);
        }
        true
    }
    pub fn remove_component<T: Component>(&mut self, id: EntityId) -> Option<T> {
        let loc = self.registry.location(id)?;
        let (from, row) = (loc.table as usize, loc.table_row as usize);
        let c = &mut self.components;
        let ty = TypeId::of::<T>();
        let col = c.tables[from].cols.get_mut(&ty)?;
        let old = values_mut::<T>(&mut *col.data).swap_remove(row);
        col.ticks.swap_remove(row);
        let tick = c.changes.advance();
        c.changes.remove(ty, id, tick);
        let to = c.toggle::<T>(from, false);
        c.relocate(&mut self.registry, id, to);
        Some(old)
    }
    pub fn component<T: Component>(&self, id: EntityId) -> Option<&T> {
        let loc = self.registry.location(id)?;
        self.components.tables[loc.table as usize]
            .get::<T>()?
            .get(loc.table_row as usize)
    }
    pub fn component_mut<T: Component>(&mut self, id: EntityId) -> Option<&mut T> {
        let loc = self.registry.location(id)?;
        let row = loc.table_row as usize;
        let c = &mut self.components;
        let col = c.tables[loc.table as usize]
            .cols
            .get_mut(&TypeId::of::<T>())?;
        col.last = c.changes.advance();
        col.ticks[row].changed = col.last;
        values_mut::<T>(&mut *col.data).get_mut(row)
    }
    pub fn query_batches<T: Component>(&self) -> impl Iterator<Item = (&[EntityId], &[T])> {
        self.components
            .matching(TypeId::of::<T>())
            .iter()
            .map(|&i| &self.components.tables[i])
            .filter(|t| !t.ids.is_empty())
            .map(|t| (t.ids.as_slice(), t.get::<T>().unwrap().as_slice()))
    }
    pub fn query<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.query_batches()
            .flat_map(|(ids, vs)| ids.iter().copied().zip(vs))
    }
    pub fn query_mut<T: Component>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        let tick = self.components.changes.advance();
        self.components
            .tables
            .iter_mut()
            .filter_map(move |t| {
                let col = t.cols.get_mut(&TypeId::of::<T>())?;
                col.write_all(tick);
                Some(t.ids.iter().copied().zip(values_mut(&mut *col.data)))
            })
            .flatten()
    }
    fn match_tables<'a>(&'a self, keys: &[TypeId]) -> impl Iterator<Item = &'a Table> + use<'a> {
        let plan = self.components.plan(keys);
        (0..plan.len()).map(move |i| &self.components.tables[plan[i]])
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
        for t in &mut self.components.tables {
            let [Some(a), Some(b)] = t
                .cols
                .get_disjoint_mut([&TypeId::of::<A>(), &TypeId::of::<B>()])
            else {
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
