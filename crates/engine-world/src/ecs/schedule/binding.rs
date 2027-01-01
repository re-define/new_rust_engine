//! Bind storage policy once per world. Signatures only append, so an existing plan
//! needs to inspect new layouts only. Rows, pages and raw addresses never enter it.
use super::Access;
use crate::{
    World,
    ecs::{ComponentRegistry, pages::Archetype},
};
use std::any::TypeId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Driver {
    Singleton,
    Tables,
    Sparse,
    Registry,
}

/// Dense component slot in a single immutable archetype layout.
#[derive(Clone, Copy)]
pub(super) struct ComponentId(pub usize);

pub(super) struct ColumnBinding {
    pub key: TypeId,
    pub slot: Option<ComponentId>,
}

#[derive(Default)]
pub(super) struct Columns {
    pub reads: Box<[ColumnBinding]>,
    pub writes: Box<[ColumnBinding]>,
}

impl Columns {
    fn bind(access: &Access, table: Option<&Archetype>) -> Self {
        let bind = |types: &[TypeId]| -> Box<[ColumnBinding]> {
            types
                .iter()
                .map(|&key| ColumnBinding {
                    key,
                    slot: table
                        .and_then(|t| t.layout.binary_search_by_key(&key, |s| s.0).ok())
                        .map(ComponentId),
                })
                .collect()
        };
        Self {
            reads: bind(&access.reads),
            writes: bind(&access.writes),
        }
    }
}

pub(super) struct Predicate {
    pub changed: bool,
    pub added: bool,
    pub enabled: bool,
}

impl Predicate {
    fn new(access: &Access, key: TypeId) -> Self {
        Self {
            changed: access.changed.contains(&key),
            added: access.added.contains(&key),
            enabled: access.enabled.contains(&key),
        }
    }

    fn filters_rows(&self) -> bool {
        self.changed || self.added || self.enabled
    }
}

pub(super) struct TableBinding {
    pub table: usize,
    pub columns: Columns,
    pub filters: Vec<(ComponentId, Predicate)>,
}

pub(super) struct QueryPlan {
    pub world_id: u64,
    pub storage_epoch: u64,
    pub driver: Driver,
    pub tables: Vec<TableBinding>,
    pub tableless: Columns,
    pub excluded_tables: Vec<bool>,
    pub sparse: Vec<(TypeId, Predicate)>,
    pub excluded_sparse: Vec<TypeId>,
    pub sparse_reads: Vec<TypeId>,
    pub sparse_values: Vec<TypeId>,
    pub writes_sparse: bool,
    dense: Vec<TypeId>,
    excluded_dense: Vec<TypeId>,
    bound: usize,
}

impl QueryPlan {
    pub fn new(world: &World, access: &Access) -> Self {
        let meta: &ComponentRegistry = &world.meta;
        let mut dense = Vec::new();
        let mut sparse = Vec::new();
        let mut sparse_values = Vec::new();
        for &key in access
            .reads
            .iter()
            .chain(&access.writes)
            .chain(&access.with)
        {
            if meta.is_sparse(key) {
                if !sparse.iter().any(|&(k, _)| k == key) {
                    sparse.push((key, Predicate::new(access, key)));
                    if access.reads.contains(&key) || access.writes.contains(&key) {
                        sparse_values.push(key);
                    }
                }
            } else if !dense.contains(&key) {
                dense.push(key);
            }
        }
        let driver = if access.is_singleton_only() {
            Driver::Singleton
        } else if !dense.is_empty() {
            Driver::Tables
        } else if !sparse.is_empty() {
            Driver::Sparse
        } else {
            Driver::Registry
        };
        let (excluded_sparse, excluded_dense) = access
            .without
            .iter()
            .copied()
            .partition(|&k| meta.is_sparse(k));
        let mut sparse_reads = access.sparse_reads.clone();
        for &key in &access.reads {
            if meta.is_sparse(key) && !sparse_reads.contains(&key) {
                sparse_reads.push(key);
            }
        }
        Self {
            world_id: world.world_id(),
            storage_epoch: meta.storage_epoch,
            driver,
            tables: Vec::new(),
            tableless: if driver == Driver::Sparse {
                Columns::bind(access, None)
            } else {
                Columns::default()
            },
            excluded_tables: Vec::new(),
            sparse,
            excluded_sparse,
            sparse_reads,
            sparse_values,
            writes_sparse: access.writes.iter().any(|&k| meta.is_sparse(k)),
            dense,
            excluded_dense,
            bound: 0,
        }
    }

    pub fn refresh(&mut self, world: &World, access: &Access) {
        let tables = &world.components.tables;
        if self.bound == tables.len() {
            return;
        }
        for (index, table) in tables.iter().enumerate().skip(self.bound) {
            let excluded = self.excluded_dense.iter().any(|&key| table.has(key));
            if self.driver != Driver::Tables {
                if !self.excluded_dense.is_empty() {
                    self.excluded_tables.push(excluded)
                }
                continue;
            }
            if excluded || !self.dense.iter().all(|&key| table.has(key)) {
                continue;
            }
            let columns = Columns::bind(access, Some(table));
            let filters = columns
                .reads
                .iter()
                .chain(&columns.writes)
                .filter_map(|col| {
                    let slot = col.slot?;
                    let filter = Predicate::new(access, col.key);
                    filter.filters_rows().then_some((slot, filter))
                })
                .collect();
            self.tables.push(TableBinding {
                table: index,
                columns,
                filters,
            });
        }
        self.bound = tables.len();
    }
}
