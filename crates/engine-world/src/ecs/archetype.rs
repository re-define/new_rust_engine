//! One dense Vec per optional component type in a signature. Table zero is
//! virtual: entities that only have spatial columns never allocate a row.
use super::*;

pub(super) trait Column: Any + Send + Sync {
    fn empty(&self) -> Box<dyn Column>;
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
    fn transfer(&mut self, row: usize, to: &mut dyn Column) {
        values_mut::<T>(to).push(self.swap_remove(row));
    }
    fn erase(&mut self, row: usize) {
        self.swap_remove(row);
    }
}
#[derive(Default)]
pub(super) struct Table {
    pub ids: Vec<EntityId>,
    pub cols: HashMap<TypeId, Box<dyn Column>>,
}
impl Table {
    fn get<T: Component>(&self) -> Option<&Vec<T>> {
        Some(values(self.cols.get(&TypeId::of::<T>())?.as_ref()))
    }
    fn remove_id(&mut self, row: usize, rows: &mut HashMap<EntityId, (usize, usize)>) {
        rows.remove(&self.ids.swap_remove(row));
        if let Some(last) = self.ids.get(row) {
            rows.get_mut(last).unwrap().1 = row;
        }
    }
}
pub(crate) struct Components {
    pub(super) tables: Vec<Table>,
    rows: HashMap<EntityId, (usize, usize)>,
    signatures: HashMap<Vec<TypeId>, usize>,
    edges: HashMap<(usize, TypeId), usize>,
}
impl Default for Components {
    fn default() -> Self {
        Self {
            tables: vec![Table::default()],
            rows: HashMap::new(),
            signatures: HashMap::from([(vec![], 0)]),
            edges: HashMap::new(),
        }
    }
}
impl Components {
    // Toggling the same type twice always returns to the original table.
    fn target<T: Component>(&mut self, from: usize) -> usize {
        let ty = TypeId::of::<T>();
        if let Some(&to) = self.edges.get(&(from, ty)) {
            return to;
        }
        let mut sig: Vec<_> = self.tables[from]
            .cols
            .keys()
            .copied()
            .filter(|t| *t != ty)
            .collect();
        if !self.tables[from].cols.contains_key(&ty) {
            sig.push(ty);
        }
        sig.sort_unstable();
        let to = *self.signatures.entry(sig).or_insert_with_key(|key| {
            let cols = key
                .iter()
                .map(|&t| {
                    let col: Box<dyn Column> = if t == ty {
                        Box::new(Vec::<T>::new())
                    } else {
                        self.tables[from].cols[&t].empty()
                    };
                    (t, col)
                })
                .collect();
            self.tables.push(Table { ids: vec![], cols });
            self.tables.len() - 1
        });
        self.edges.insert((from, ty), to);
        self.edges.insert((to, ty), from);
        to
    }
    fn toggle<T: Component>(
        &mut self,
        id: EntityId,
        from: usize,
        row: usize,
        value: Option<T>,
    ) -> Option<T> {
        let to = self.target::<T>(from);
        let [a, b] = self.tables.get_disjoint_mut([from, to]).unwrap();
        let ty = TypeId::of::<T>();
        let old = if let Some(v) = value {
            values_mut::<T>(b.cols.get_mut(&ty).unwrap().as_mut()).push(v);
            None
        } else {
            Some(values_mut::<T>(a.cols.get_mut(&ty).unwrap().as_mut()).swap_remove(row))
        };
        if from != 0 {
            for (key, col) in &mut a.cols {
                if *key != ty {
                    col.transfer(row, b.cols.get_mut(key).unwrap().as_mut());
                }
            }
            a.remove_id(row, &mut self.rows);
        }
        if to != 0 {
            self.rows.insert(id, (to, b.ids.len()));
            b.ids.push(id);
        }
        old
    }
    pub(crate) fn clear_entity(&mut self, id: EntityId) {
        if let Some(&(table, row)) = self.rows.get(&id) {
            let t = &mut self.tables[table];
            for c in t.cols.values_mut() {
                c.erase(row);
            }
            t.remove_id(row, &mut self.rows);
        }
    }
}
impl World {
    pub fn insert_component<T: Component>(&mut self, id: EntityId, value: T) -> bool {
        if !self.is_alive(id) {
            return false;
        }
        let c = &mut self.components;
        let (table, row) = c.rows.get(&id).copied().unwrap_or_default();
        if let Some(col) = c.tables[table].cols.get_mut(&TypeId::of::<T>()) {
            values_mut::<T>(col.as_mut())[row] = value;
        } else {
            c.toggle(id, table, row, Some(value));
        }
        true
    }
    /// Batch edits reuse signature transitions. Repeated IDs replace in order.
    pub fn insert_batch<T: Component>(
        &mut self,
        entries: impl IntoIterator<Item = (EntityId, T)>,
    ) -> usize {
        let mut n = 0;
        for (id, value) in entries {
            n += usize::from(self.insert_component(id, value));
        }
        n
    }
    pub fn remove_component<T: Component>(&mut self, id: EntityId) -> Option<T> {
        let c = &mut self.components;
        let &(table, row) = c.rows.get(&id)?;
        c.tables[table].get::<T>()?;
        c.toggle::<T>(id, table, row, None)
    }
    pub fn component<T: Component>(&self, id: EntityId) -> Option<&T> {
        let &(table, row) = self.components.rows.get(&id)?;
        self.components.tables[table].get::<T>()?.get(row)
    }
    pub fn component_mut<T: Component>(&mut self, id: EntityId) -> Option<&mut T> {
        let &(table, row) = self.components.rows.get(&id)?;
        values_mut(
            self.components.tables[table]
                .cols
                .get_mut(&TypeId::of::<T>())?
                .as_mut(),
        )
        .get_mut(row)
    }
    pub fn query_batches<T: Component>(&self) -> impl Iterator<Item = (&[EntityId], &[T])> {
        self.components
            .tables
            .iter()
            .filter(|t| !t.ids.is_empty())
            .filter_map(|t| Some((t.ids.as_slice(), t.get::<T>()?.as_slice())))
    }
    pub fn query<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.query_batches()
            .flat_map(|(ids, vs)| ids.iter().copied().zip(vs))
    }
    pub fn query_mut<T: Component>(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        self.components
            .tables
            .iter_mut()
            .filter_map(|t| {
                let col = t.cols.get_mut(&TypeId::of::<T>())?;
                Some(t.ids.iter().copied().zip(values_mut(col.as_mut())))
            })
            .flatten()
    }
    pub fn query2<A: Component, B: Component>(&self) -> impl Iterator<Item = (EntityId, &A, &B)> {
        self.components
            .tables
            .iter()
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
        self.components
            .tables
            .iter()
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
        for t in &mut self.components.tables {
            let [Some(a), Some(b)] = t
                .cols
                .get_disjoint_mut([&TypeId::of::<A>(), &TypeId::of::<B>()])
            else {
                continue;
            };
            for ((&id, a), b) in t
                .ids
                .iter()
                .zip(values_mut(a.as_mut()))
                .zip(values(b.as_ref()))
            {
                visit(id, a, b);
            }
        }
    }
}
