//! World-facing archetype component insertion, removal, access, and typed multi-column queries.

use super::super::{HookKind, OnAdd, OnInsert, OnRemove, OnReplace, StructuralEvent};
use super::*;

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

    /// Dense activated pages in query order. An immutable borrow freezes residency,
    /// so consecutive pages owned by one cell can share a single lookup.
    pub fn query_activated_batches<T: Component>(
        &self,
    ) -> impl Iterator<Item = (&[EntityId], &[T])> {
        let mut last = None;
        let mut active = true;
        self.matching_pages(TypeId::of::<T>())
            .filter_map(move |page| {
                if last != page.owner {
                    last = page.owner;
                    active = last.is_none_or(|c| {
                        self.chunk_residency(c) == crate::ChunkResidency::Activated
                    });
                }
                active.then(|| (page.ids.as_slice(), page.get::<T>().unwrap().as_slice()))
            })
    }

    /// Components present in the live world, independent of the simulation domains.
    /// Sparse pools can mix owners, so their rows need individual residency checks.
    pub fn query_activated<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        let dense = self
            .query_activated_batches::<T>()
            .flat_map(|(ids, values)| ids.iter().copied().zip(values));
        dense.chain(
            self.query_sparse::<T>()
                .filter(|&(id, _)| self.is_entity_activated(id)),
        )
    }

    pub fn query_active<T: Component>(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.query_domain(crate::SimulationDomain::Any)
    }

    pub fn query_domain<T: Component>(
        &self,
        domain: crate::SimulationDomain,
    ) -> impl Iterator<Item = (EntityId, &T)> {
        let table_iter = self
            .components
            .matching(TypeId::of::<T>())
            .iter()
            .flat_map(|&i| self.components.tables[i].active_pages())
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

    pub(in super::super) fn matching_pages(&self, key: TypeId) -> impl Iterator<Item = &Table> {
        self.components
            .matching(key)
            .iter()
            .flat_map(|&i| self.components.tables[i].live_pages())
    }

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
            || self.observers.has_observers(TypeId::of::<OnAdd<T>>())
            || self.observers.has_observers(TypeId::of::<OnInsert<T>>())
            || self.observers.has_observers(TypeId::of::<OnReplace<T>>());

        if needs_scope {
            self.begin_structural_scope();
        }
        let tick = self.components.changes.advance();
        if existed {
            if self.meta.has_hooks(ty) {
                self.run_component_hooks(id, ty, HookKind::OnReplace, tick);
            }
            self.emit_lifecycle_observer(OnReplace::<T>::new(id, tick));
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
                self.run_component_hooks(id, ty, HookKind::OnAdd, tick);
                self.emit_structural(StructuralEvent::ComponentAdded {
                    entity: id,
                    component: ty,
                    tick,
                });
                self.emit_lifecycle_observer(OnAdd::<T>::new(id, tick));
            } else {
                self.emit_structural(StructuralEvent::ComponentReplaced {
                    entity: id,
                    component: ty,
                    tick,
                });
            }
            self.run_component_hooks(id, ty, HookKind::OnInsert, tick);
            self.emit_structural(StructuralEvent::ComponentInserted {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(OnInsert::<T>::new(id, tick));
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
        let has_obs = self.observers.has_observers(TypeId::of::<OnRemove<T>>());
        let needs_scope = has_hook || has_obs;
        let tick = self.components.changes.advance();
        if needs_scope {
            self.begin_structural_scope();
            if has_hook {
                self.run_component_hooks(id, ty, HookKind::OnRemove, tick);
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
            self.emit_structural(StructuralEvent::ComponentRemoved {
                entity: id,
                component: ty,
                tick,
            });
            self.emit_lifecycle_observer(OnRemove::<T>::new(id, tick));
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
        let sparse = self
            .sparse
            .set_mut::<T>()
            .into_iter()
            .flat_map(move |s| s.tracked_iter_mut(tick));
        self.components
            .tables
            .iter_mut()
            .flat_map(|a| a.live_pages_mut(false))
            .filter_map(move |t| {
                let col = t.cols.get_mut(TypeId::of::<T>())?;
                Some(t.ids.iter().copied().zip(col.tracked_values_mut(tick)))
            })
            .flatten()
            .chain(sparse)
    }

    fn sparse_candidates(&self, keys: &[TypeId]) -> &[EntityId] {
        keys.iter()
            .filter_map(|key| self.sparse.sets.get(key))
            .min_by_key(|set| set.len_erased())
            .map_or(&[], |set| set.ids_and_ticks_erased().0)
    }

    fn match_tables<'a>(&'a self, keys: &[TypeId]) -> impl Iterator<Item = &'a Table> + use<'a> {
        let plan = self.components.plan(keys);
        (0..plan.len()).flat_map(move |i| self.components.tables[plan[i]].live_pages())
    }

    pub fn query2<A: Component, B: Component>(&self) -> impl Iterator<Item = (EntityId, &A, &B)> {
        let keys = [TypeId::of::<A>(), TypeId::of::<B>()];
        let sparse = self
            .sparse_candidates(&keys)
            .iter()
            .filter_map(|&id| Some((id, self.component::<A>(id)?, self.component::<B>(id)?)));
        self.match_tables(&keys)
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
            .chain(sparse)
    }

    pub fn query3<A: Component, B: Component, C: Component>(
        &self,
    ) -> impl Iterator<Item = (EntityId, &A, &B, &C)> {
        let keys = [TypeId::of::<A>(), TypeId::of::<B>(), TypeId::of::<C>()];
        let sparse = self.sparse_candidates(&keys).iter().filter_map(|&id| {
            Some((
                id,
                self.component::<A>(id)?,
                self.component::<B>(id)?,
                self.component::<C>(id)?,
            ))
        });
        self.match_tables(&keys)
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
            .chain(sparse)
    }

    pub fn for_each_mut_with<A: Component, B: Component>(
        &mut self,
        mut visit: impl FnMut(EntityId, &mut A, &B),
    ) {
        assert_ne!(TypeId::of::<A>(), TypeId::of::<B>());
        let keys = [TypeId::of::<A>(), TypeId::of::<B>()];
        if keys.iter().any(|&key| self.meta.is_sparse(key)) {
            let ids = self.sparse_candidates(&keys).to_vec();
            let values = self
                .select_mut_with_ref::<A, B>(&ids)
                .expect("sparse pool IDs are unique and component types are distinct");
            for (id, row) in ids.into_iter().zip(values) {
                if let Some((a, b)) = row {
                    visit(id, a, b)
                }
            }
            return;
        }
        let tick = self.components.changes.advance();
        self.components.changes.write(TypeId::of::<A>());
        for t in self
            .components
            .tables
            .iter_mut()
            .flat_map(|a| a.live_pages_mut(false))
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
