//! A tuple moves an entity directly to the union signature. Plan one
//! transition per source archetype and stream directly into the target pages.
//! If any bundle component declares `StoragePolicy::Sparse`, `requires`, or lifecycle hooks,
//! falls back cleanly to per-component insertion inside one deferred structural scope.
use super::archetype::{ColumnSpec, Table, spec};
use super::*;

pub trait Bundle: Sized {
    fn insert(world: &mut World, entries: impl IntoIterator<Item = (EntityId, Self)>) -> usize;
}
macro_rules! bundle {
    ($($t:ident $i:tt),+) => {
        impl<$($t:Component),+> Bundle for ($($t,)+) {
            fn insert(world:&mut World, entries:impl IntoIterator<Item=(EntityId,Self)>)->usize {
                let special = $(
                    world.meta.is_sparse(TypeId::of::<$t>())
                    || world.meta.has_requires(TypeId::of::<$t>())
                    || world.meta.has_hooks(TypeId::of::<$t>())
                    || world.observers.has_observers(TypeId::of::<OnAdd<$t>>())
                    || world.observers.has_observers(TypeId::of::<OnInsert<$t>>())
                    || world.observers.has_observers(TypeId::of::<OnReplace<$t>>())
                )||+;
                if special {
                    world.begin_structural_scope();
                    let mut count = 0;
                    for (id, bundle) in entries {
                        if !world.is_alive(id) {
                            continue;
                        }
                        $(world.insert_component(id, bundle.$i);)+
                        count += 1;
                    }
                    world.end_structural_scope();
                    return count;
                }
                world.apply_bundles(entries,&[$(spec::<$t>()),+],|bundle,table,row,tick|{
                    $(table.cols.get_mut(TypeId::of::<$t>()).unwrap().put(row,bundle.$i,tick);)+
                })
            }
        }
    }
}
bundle!(A 0);
bundle!(A 0,B 1);
bundle!(A 0,B 1,C 2);
bundle!(A 0,B 1,C 2,D 3);
bundle!(A 0,B 1,C 2,D 3,E 4);
bundle!(A 0,B 1,C 2,D 3,E 4,F 5);
impl World {
    pub fn insert_batch<T: Component>(
        &mut self,
        entries: impl IntoIterator<Item = (EntityId, T)>,
    ) -> usize {
        self.insert_bundle_batch(entries.into_iter().map(|(id, v)| (id, (v,))))
    }
    pub fn insert_bundle<B: Bundle>(&mut self, id: EntityId, bundle: B) -> bool {
        self.insert_bundle_batch([(id, bundle)]) != 0
    }
    pub fn insert_bundle_batch<B: Bundle>(
        &mut self,
        entries: impl IntoIterator<Item = (EntityId, B)>,
    ) -> usize {
        B::insert(self, entries)
    }
    fn apply_bundles<B>(
        &mut self,
        entries: impl IntoIterator<Item = (EntityId, B)>,
        spec: &[ColumnSpec],
        store: impl Fn(B, &mut Table, usize, u64),
    ) -> usize {
        assert!(
            spec.iter()
                .enumerate()
                .all(|(i, a)| spec[..i].iter().all(|b| a.0 != b.0)),
            "duplicate component type in bundle"
        );
        let mut plans = HashMap::new();
        let c = &mut self.components;
        let mut count = 0;
        let tick = c.changes.advance();
        for column in spec {
            c.changes.write(column.0);
        }
        for (id, bundle) in entries {
            let Some(loc) = self.registry.location(id) else {
                continue;
            };
            let from = loc.table as usize;
            let to = *plans
                .entry(from)
                .or_insert_with(|| c.target(from, spec, None));
            let (page, row) = c.relocate(&mut self.registry, id, to);
            store(bundle, &mut c.tables[to].pages[page], row, tick);
            count += 1;
        }
        count
    }

    pub fn spawn_batch<B: Bundle>(
        &mut self,
        entries: impl IntoIterator<Item = (EntitySpawnDesc, B)>,
    ) -> anyhow::Result<Vec<EntityId>> {
        let mut batch = Vec::new();
        for (desc, values) in entries {
            match self.spawn(desc) {
                Ok(id) => batch.push((id, values)),
                Err(e) => {
                    for (id, _) in batch {
                        self.despawn(id);
                    }
                    return Err(e);
                }
            }
        }
        let ids = batch.iter().map(|(id, _)| *id).collect();
        self.insert_bundle_batch(batch);
        Ok(ids)
    }
}
