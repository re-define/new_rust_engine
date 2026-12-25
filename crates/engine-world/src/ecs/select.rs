//! Gather typed columns in caller order across both `StoragePolicy::Table` and
//! `StoragePolicy::Sparse` components. A sparse mover or pose work list must not scan
//! inactive entities or borrow stale generations.
use super::{
    archetype::{Packed, Table, values, values_mut},
    pages::RowMask,
    *,
};

use crate::world::EntityRegistry;

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub(super) struct Row {
    table: usize,
    page: usize,
    row: usize,
    index: usize,
}

fn selected_column<'a, T: Component>(
    column: &'a mut Packed,
    rows: &[Row],
    tick: u64,
) -> std::slice::IterMut<'a, T> {
    for row in rows {
        column.mark(row.row, tick);
        column.ticks[row.row].changed = tick;
    }
    values_mut(&mut *column.data).iter_mut()
}

type PairWith<'a, A, B, C> = Option<(&'a mut A, &'a mut B, Option<&'a mut C>)>;

/// Reject duplicate live entities in `ids` before mutably borrowing any storage.
fn ensure_unique_live_ids(registry: &EntityRegistry, ids: &[EntityId]) -> anyhow::Result<()> {
    let mut live: Vec<u32> = ids
        .iter()
        .filter_map(|&id| registry.location(id).map(|_| id.index))
        .collect();
    if !live.is_sorted() {
        live.sort_unstable();
    }
    anyhow::ensure!(
        !live.windows(2).any(|w| w[0] == w[1]),
        "duplicate entity in mutable selection"
    );
    Ok(())
}

/// Gather a single `Table`-backed column for caller-selected `ids` (matching only `allowed` indices).
fn gather_table_column<'a, T: Component>(
    c: &'a mut Components,
    registry: &EntityRegistry,
    ids: &[EntityId],
    allowed: &[bool],
    tick: u64,
) -> Vec<Option<&'a mut T>> {
    let mut out = Vec::with_capacity(ids.len());
    out.resize_with(ids.len(), || None);
    let slots = &mut c.selection;
    slots.clear();
    slots.extend(ids.iter().enumerate().filter_map(|(index, &id)| {
        if !allowed[index] {
            return None;
        }
        let loc = registry.location(id)?;
        (loc.table != 0).then_some(Row {
            table: loc.table as usize,
            page: loc.page as usize,
            row: loc.table_row as usize,
            index,
        })
    }));
    if slots.is_empty() {
        return out;
    }
    if !slots.is_sorted() {
        slots.sort_unstable();
    }
    let mut tables = c.tables.iter_mut();
    let mut table_start = 0;
    for records in slots.chunk_by(|a, b| a.table == b.table) {
        let table = records[0].table;
        let mut pages = tables.nth(table - table_start).unwrap().pages.iter_mut();
        table_start = table + 1;
        let mut page_start = 0;
        for group in records.chunk_by(|a, b| a.page == b.page) {
            let page = group[0].page;
            let page_tbl = pages.nth(page - page_start).unwrap();
            page_start = page + 1;
            let Some(col) = page_tbl.cols.get_mut(TypeId::of::<T>()) else {
                continue;
            };
            let mut data = selected_column::<T>(col, group, tick);
            let mut start = 0;
            for r in group {
                out[r.index] = data.nth(r.row - start);
                start = r.row + 1;
            }
        }
    }
    out
}

/// Gather two distinct `Table`-backed columns for caller-selected `ids` (matching only `allowed`).
fn gather_table_pair<'a, A: Component, B: Component>(
    c: &'a mut Components,
    registry: &EntityRegistry,
    ids: &[EntityId],
    allowed: &[bool],
    tick: u64,
) -> (Vec<Option<&'a mut A>>, Vec<Option<&'a mut B>>) {
    let mut out_a = Vec::with_capacity(ids.len());
    let mut out_b = Vec::with_capacity(ids.len());
    out_a.resize_with(ids.len(), || None);
    out_b.resize_with(ids.len(), || None);
    let slots = &mut c.selection;
    slots.clear();
    slots.extend(ids.iter().enumerate().filter_map(|(index, &id)| {
        if !allowed[index] {
            return None;
        }
        let loc = registry.location(id)?;
        (loc.table != 0).then_some(Row {
            table: loc.table as usize,
            page: loc.page as usize,
            row: loc.table_row as usize,
            index,
        })
    }));
    if slots.is_empty() {
        return (out_a, out_b);
    }
    if !slots.is_sorted() {
        slots.sort_unstable();
    }
    let mut tables = c.tables.iter_mut();
    let mut table_start = 0;
    for records in slots.chunk_by(|a, b| a.table == b.table) {
        let table = records[0].table;
        let mut pages = tables.nth(table - table_start).unwrap().pages.iter_mut();
        table_start = table + 1;
        let mut page_start = 0;
        for group in records.chunk_by(|a, b| a.page == b.page) {
            let page = group[0].page;
            let page_tbl = pages.nth(page - page_start).unwrap();
            page_start = page + 1;
            let Some([ca, cb]) = page_tbl.cols.pair_mut::<A, B>() else {
                continue;
            };
            let mut ia = selected_column::<A>(ca, group, tick);
            let mut ib = selected_column::<B>(cb, group, tick);
            let mut start = 0;
            for r in group {
                let skip = r.row - start;
                out_a[r.index] = ia.nth(skip);
                out_b[r.index] = ib.nth(skip);
                start = r.row + 1;
            }
        }
    }
    (out_a, out_b)
}

/// Gather a single `Sparse`-backed column for caller-selected `ids` (matching only `allowed`).
fn gather_sparse_column<'a, T: Component>(
    set: Option<&'a mut SparseSet<T>>,
    ids: &[EntityId],
    allowed: &[bool],
    tick: u64,
) -> Vec<Option<&'a mut T>> {
    let Some(set) = set else {
        let mut out = Vec::with_capacity(ids.len());
        out.resize_with(ids.len(), || None);
        return out;
    };
    let mut entries: Vec<(usize, usize)> = ids
        .iter()
        .enumerate()
        .filter_map(|(idx, &id)| {
            if !allowed[idx] {
                return None;
            }
            set.dense_index(id).map(|dense| (dense, idx))
        })
        .collect();
    set.gather_mut_by_dense(&mut entries, ids.len(), tick)
}

impl World {
    /// Reuse a typed page slice (or transparent `SparseSet<T>` lookup for `StoragePolicy::Sparse`)
    /// for sparse, read-only work lists. Every lookup still validates the entity generation.
    pub fn column_reader<'a, T: Component>(&'a self) -> impl FnMut(EntityId) -> Option<&'a T> {
        let is_sparse = self.meta.is_sparse(TypeId::of::<T>());
        let sparse_set = is_sparse.then(|| self.sparse.set::<T>()).flatten();
        let mut last = (0u16, 0u32);
        let mut values: &[T] = &[];
        move |id| {
            let loc = self.registry.location(id)?;
            if is_sparse {
                return sparse_set?.get(id);
            }
            let key = (loc.table, loc.page);
            if key != last {
                last = key;
                values = self
                    .components
                    .page(loc)
                    .and_then(|p| p.get::<T>())
                    .map_or(&[], Vec::as_slice);
            }
            values.get(loc.table_row as usize)
        }
    }

    fn visit_selected<'a>(
        &'a mut self,
        ids: &[EntityId],
        keys: &[TypeId],
        mut visit: impl FnMut(&'a mut Table, &[Row], u64),
    ) -> anyhow::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let c = &mut self.components;
        let slots = &mut c.selection;
        slots.clear();
        slots.extend(ids.iter().enumerate().filter_map(|(index, &id)| {
            let loc = self.registry.location(id)?;
            (loc.table != 0).then_some(Row {
                table: loc.table as usize,
                page: loc.page as usize,
                row: loc.table_row as usize,
                index,
            })
        }));
        if !slots.is_sorted() {
            slots.sort_unstable();
        }
        // Reject before marking or lending any row. Duplicate stale ids have no storage.
        anyhow::ensure!(
            !slots
                .windows(2)
                .any(|p| (p[0].table, p[0].page, p[0].row) == (p[1].table, p[1].page, p[1].row)),
            "duplicate entity in mutable selection"
        );
        let tick = c.changes.advance();
        for &key in keys {
            c.changes.write(key);
        }
        let mut tables = c.tables.iter_mut();
        let mut table_start = 0;
        for records in slots.chunk_by(|a, b| a.table == b.table) {
            let table = records[0].table;
            let mut pages = tables.nth(table - table_start).unwrap().pages.iter_mut();
            table_start = table + 1;
            let mut page_start = 0;
            for group in records.chunk_by(|a, b| a.page == b.page) {
                let page = group[0].page;
                visit(pages.nth(page - page_start).unwrap(), group, tick);
                page_start = page + 1;
            }
        }
        Ok(())
    }

    /// The returned vector has the same length and order as `ids`. Missing or
    /// recycled entities yield None. Two references to one live row are rejected.
    /// Transparently supports both `StoragePolicy::Table` and `StoragePolicy::Sparse`.
    pub fn select_mut<T: Component>(
        &mut self,
        ids: &[EntityId],
    ) -> anyhow::Result<Vec<Option<&mut T>>> {
        let ty = TypeId::of::<T>();
        if self.meta.is_sparse(ty) {
            ensure_unique_live_ids(&self.registry, ids)?;
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let allowed: Vec<bool> = ids
                .iter()
                .map(|&id| self.registry.location(id).is_some())
                .collect();
            let tick = self.components.changes.advance();
            self.components.changes.write(ty);
            return Ok(gather_sparse_column(
                self.sparse.set_mut::<T>(),
                ids,
                &allowed,
                tick,
            ));
        }

        let mut out = Vec::with_capacity(ids.len());
        out.resize_with(ids.len(), || None);
        self.visit_selected(ids, &[ty], |page, rows, tick| {
            let Some(col) = page.cols.get_mut(ty) else {
                return;
            };
            let mut data = selected_column::<T>(col, rows, tick);
            let mut start = 0;
            for r in rows {
                out[r.index] = data.nth(r.row - start);
                start = r.row + 1;
            }
        })?;
        Ok(out)
    }

    /// Joint selection marks only rows which have both requested components.
    /// Transparently supports any combination of `StoragePolicy::Table` and `StoragePolicy::Sparse`.
    pub fn select_pair_mut<A: Component, B: Component>(
        &mut self,
        ids: &[EntityId],
    ) -> anyhow::Result<Vec<Option<(&mut A, &mut B)>>> {
        let ta = TypeId::of::<A>();
        let tb = TypeId::of::<B>();
        anyhow::ensure!(ta != tb, "duplicate component in mutable selection");
        let a_sparse = self.meta.is_sparse(ta);
        let b_sparse = self.meta.is_sparse(tb);

        if !a_sparse && !b_sparse {
            let mut out = Vec::with_capacity(ids.len());
            out.resize_with(ids.len(), || None);
            self.visit_selected(ids, &[ta, tb], |page, rows, tick| {
                let Some([a, b]) = page.cols.pair_mut::<A, B>() else {
                    return;
                };
                let mut a = selected_column::<A>(a, rows, tick);
                let mut b = selected_column::<B>(b, rows, tick);
                let mut start = 0;
                for r in rows {
                    let skip = r.row - start;
                    out[r.index] = a.nth(skip).zip(b.nth(skip));
                    start = r.row + 1;
                }
            })?;
            return Ok(out);
        }

        ensure_unique_live_ids(&self.registry, ids)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // Only mark & borrow rows that possess BOTH `A` and `B`.
        let both: Vec<bool> = ids
            .iter()
            .map(|&id| self.has_component::<A>(id) && self.has_component::<B>(id))
            .collect();
        let tick = self.components.changes.advance();
        self.components.changes.write(ta);
        self.components.changes.write(tb);

        let (va, vb) = match (a_sparse, b_sparse) {
            (true, true) => {
                let (sa, sb) = self.sparse.sets_pair_mut::<A, B>();
                (
                    gather_sparse_column(sa, ids, &both, tick),
                    gather_sparse_column(sb, ids, &both, tick),
                )
            }
            (true, false) => (
                gather_sparse_column(self.sparse.set_mut::<A>(), ids, &both, tick),
                gather_table_column::<B>(&mut self.components, &self.registry, ids, &both, tick),
            ),
            (false, true) => (
                gather_table_column::<A>(&mut self.components, &self.registry, ids, &both, tick),
                gather_sparse_column(self.sparse.set_mut::<B>(), ids, &both, tick),
            ),
            (false, false) => unreachable!(),
        };
        Ok(va.into_iter().zip(vb).map(|(a, b)| a.zip(b)).collect())
    }

    /// Gather a required pair and borrow an optional third column only for
    /// matching rows. Untouched optional rows retain their previous change tick.
    /// Transparently supports any combination of `StoragePolicy::Table` and `StoragePolicy::Sparse`.
    pub fn select_pair_with_mut<A: Component, B: Component, C: Component>(
        &mut self,
        ids: &[EntityId],
        include: impl Fn(&C) -> bool,
    ) -> anyhow::Result<Vec<PairWith<'_, A, B, C>>> {
        let keys = [TypeId::of::<A>(), TypeId::of::<B>(), TypeId::of::<C>()];
        anyhow::ensure!(
            keys[0] != keys[1] && keys[0] != keys[2] && keys[1] != keys[2],
            "duplicate component in mutable selection"
        );
        let a_sparse = self.meta.is_sparse(keys[0]);
        let b_sparse = self.meta.is_sparse(keys[1]);
        let c_sparse = self.meta.is_sparse(keys[2]);

        if !a_sparse && !b_sparse && !c_sparse {
            let mut out = Vec::with_capacity(ids.len());
            out.resize_with(ids.len(), || None);
            self.visit_selected(ids, &keys, |page, rows, tick| {
                let Some((a, b, c)) = page.cols.pair_with_mut::<A, B, C>() else {
                    return;
                };
                let mut a = selected_column::<A>(a, rows, tick);
                let mut b = selected_column::<B>(b, rows, tick);
                let mut active = RowMask::default();
                let mut extra = c.map(|c| {
                    let items = values::<C>(&*c.data);
                    for r in rows {
                        active.set(r.row, include(&items[r.row]));
                    }
                    c.write_active(tick, &active);
                    values_mut::<C>(&mut *c.data).iter_mut()
                });
                let mut start = 0;
                for r in rows {
                    let skip = r.row - start;
                    let item = extra
                        .as_mut()
                        .and_then(|it| it.nth(skip))
                        .filter(|_| active.has(r.row));
                    out[r.index] = a.nth(skip).zip(b.nth(skip)).map(|(a, b)| (a, b, item));
                    start = r.row + 1;
                }
            })?;
            return Ok(out);
        }

        ensure_unique_live_ids(&self.registry, ids)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let both: Vec<bool> = ids
            .iter()
            .map(|&id| self.has_component::<A>(id) && self.has_component::<B>(id))
            .collect();
        let opt_c: Vec<bool> = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| both[i] && self.component::<C>(id).is_some_and(&include))
            .collect();
        let any_c = opt_c.iter().any(|&v| v);

        let tick = self.components.changes.advance();
        self.components.changes.write(keys[0]);
        self.components.changes.write(keys[1]);
        if any_c {
            self.components.changes.write(keys[2]);
        }

        let (va, vb, vc) = match (a_sparse, b_sparse, c_sparse) {
            (true, true, true) => {
                let (sa, sb, sc) = self.sparse.sets_triple_mut::<A, B, C>();
                (
                    gather_sparse_column(sa, ids, &both, tick),
                    gather_sparse_column(sb, ids, &both, tick),
                    gather_sparse_column(sc, ids, &opt_c, tick),
                )
            }
            (true, true, false) => {
                let (sa, sb) = self.sparse.sets_pair_mut::<A, B>();
                (
                    gather_sparse_column(sa, ids, &both, tick),
                    gather_sparse_column(sb, ids, &both, tick),
                    gather_table_column::<C>(&mut self.components, &self.registry, ids, &opt_c, tick),
                )
            }
            (true, false, true) => {
                let (sa, sc) = self.sparse.sets_pair_mut::<A, C>();
                (
                    gather_sparse_column(sa, ids, &both, tick),
                    gather_table_column::<B>(&mut self.components, &self.registry, ids, &both, tick),
                    gather_sparse_column(sc, ids, &opt_c, tick),
                )
            }
            (false, true, true) => {
                let (sb, sc) = self.sparse.sets_pair_mut::<B, C>();
                (
                    gather_table_column::<A>(&mut self.components, &self.registry, ids, &both, tick),
                    gather_sparse_column(sb, ids, &both, tick),
                    gather_sparse_column(sc, ids, &opt_c, tick),
                )
            }
            (false, false, true) => {
                let (va, vb) =
                    gather_table_pair::<A, B>(&mut self.components, &self.registry, ids, &both, tick);
                let vc = gather_sparse_column(self.sparse.set_mut::<C>(), ids, &opt_c, tick);
                (va, vb, vc)
            }
            (false, true, false) => {
                // `A` and `C` both live in Table storage; borrow them disjointly per page.
                let (va, vc) = gather_table_pair_optional::<A, C>(
                    &mut self.components,
                    &self.registry,
                    ids,
                    &both,
                    &opt_c,
                    tick,
                );
                let vb = gather_sparse_column(self.sparse.set_mut::<B>(), ids, &both, tick);
                (va, vb, vc)
            }
            (true, false, false) => {
                let (vb, vc) = gather_table_pair_optional::<B, C>(
                    &mut self.components,
                    &self.registry,
                    ids,
                    &both,
                    &opt_c,
                    tick,
                );
                let va = gather_sparse_column(self.sparse.set_mut::<A>(), ids, &both, tick);
                (va, vb, vc)
            }
            (false, false, false) => unreachable!(),
        };

        Ok(va
            .into_iter()
            .zip(vb)
            .zip(vc)
            .map(|((a, b), c)| a.zip(b).map(|(a, b)| (a, b, c)))
            .collect())
    }
}

/// Borrow required table column `R` (on `req_mask`) and optional table column `O` (on `opt_mask`)
/// disjointly from `Components` without aliasing the same `Table`.
fn gather_table_pair_optional<'a, R: Component, O: Component>(
    c: &'a mut Components,
    registry: &EntityRegistry,
    ids: &[EntityId],
    req_mask: &[bool],
    opt_mask: &[bool],
    tick: u64,
) -> (Vec<Option<&'a mut R>>, Vec<Option<&'a mut O>>) {
    let mut out_r = Vec::with_capacity(ids.len());
    let mut out_o = Vec::with_capacity(ids.len());
    out_r.resize_with(ids.len(), || None);
    out_o.resize_with(ids.len(), || None);
    let slots = &mut c.selection;
    slots.clear();
    slots.extend(ids.iter().enumerate().filter_map(|(index, &id)| {
        if !req_mask[index] {
            return None;
        }
        let loc = registry.location(id)?;
        (loc.table != 0).then_some(Row {
            table: loc.table as usize,
            page: loc.page as usize,
            row: loc.table_row as usize,
            index,
        })
    }));
    if slots.is_empty() {
        return (out_r, out_o);
    }
    if !slots.is_sorted() {
        slots.sort_unstable();
    }
    let mut tables = c.tables.iter_mut();
    let mut table_start = 0;
    for records in slots.chunk_by(|a, b| a.table == b.table) {
        let table = records[0].table;
        let mut pages = tables.nth(table - table_start).unwrap().pages.iter_mut();
        table_start = table + 1;
        let mut page_start = 0;
        for group in records.chunk_by(|a, b| a.page == b.page) {
            let page = group[0].page;
            let page_tbl = pages.nth(page - page_start).unwrap();
            page_start = page + 1;
            if page_tbl.cols.get(TypeId::of::<O>()).is_some() {
                let Some([cr, co]) = page_tbl.cols.pair_mut::<R, O>() else {
                    continue;
                };
                let mut ir = selected_column::<R>(cr, group, tick);
                let mut active = RowMask::default();
                for r in group {
                    if opt_mask[r.index] {
                        active.set(r.row, true);
                    }
                }
                if active.any() {
                    co.write_active(tick, &active);
                }
                let mut io = values_mut::<O>(&mut *co.data).iter_mut();
                let mut start = 0;
                for r in group {
                    let skip = r.row - start;
                    out_r[r.index] = ir.nth(skip);
                    let o_val = io.nth(skip);
                    out_o[r.index] = o_val.filter(|_| opt_mask[r.index]);
                    start = r.row + 1;
                }
            } else if let Some(cr) = page_tbl.cols.get_mut(TypeId::of::<R>()) {
                let mut ir = selected_column::<R>(cr, group, tick);
                let mut start = 0;
                for r in group {
                    out_r[r.index] = ir.nth(r.row - start);
                    start = r.row + 1;
                }
            }
        }
    }
    (out_r, out_o)
}

#[test]
fn optional_column_selection_marks_only_opted_in_rows() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 4)?;
    let mut ids = Vec::new();
    for i in 0..350_u32 {
        let id = world.spawn(Default::default())?;
        world.insert_bundle(id, (i, i as i64));
        if i != 3 {
            world.insert_component(id, i % 2 == 0);
        }
        ids.push(id);
    }
    world.remove_component::<i64>(ids[4]);
    world.despawn(ids[8]);
    let selected = [ids[302], ids[1], ids[3], ids[4], ids[8], ids[7], ids[2]];
    let before = world.change_tick();
    let mut extra = Vec::new();
    let mut found = 0;
    for (a, b, c) in world
        .select_pair_with_mut::<u32, i64, bool>(&selected, |v| *v)?
        .into_iter()
        .flatten()
    {
        found += 1;
        assert_eq!(*a as i64, *b);
        if let Some(flag) = c {
            extra.push(*a);
            *flag = false;
        }
    }
    assert_eq!(found, 5);
    assert_eq!(extra, [302, 2]);
    assert_eq!(world.query_changed::<bool>(before).count(), 2);
    assert_eq!(world.query_changed::<i64>(before).count(), 5);
    let before = world.change_tick();
    assert!(
        world
            .select_pair_with_mut::<u32, i64, u32>(&selected, |_| true)
            .is_err()
    );
    assert!(
        world
            .select_pair_with_mut::<u32, i64, bool>(&[ids[0], ids[0]], |_| true)
            .is_err()
    );
    assert_eq!(world.query_changed::<bool>(before).count(), 0);
    Ok(())
}

#[test]
fn sparse_edits_preserve_input_order_across_pages_and_reject_aliases() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 4)?;
    let mut ids = vec![];
    for i in 0..1200_u32 {
        let id = w.spawn(Default::default())?;
        w.insert_bundle(id, (i, i as i64));
        ids.push(id);
    }
    w.insert_component(ids[37], true);
    w.remove_component::<i64>(ids[703]);
    w.despawn(ids[802]);
    let new_id = w.spawn(Default::default())?;
    w.insert_bundle(new_id, (9000_u32, 100_i64));
    let before = w.change_tick();
    let input = [
        ids[832], ids[37], ids[802], ids[703], ids[0], ids[1100], new_id,
    ];
    for (i, values) in w
        .select_pair_mut::<u32, i64>(&input)?
        .into_iter()
        .enumerate()
    {
        match values {
            None => assert!(matches!(i, 2 | 3)),
            Some((a, b)) => {
                assert_eq!(*a, [832, 37, 0, 0, 0, 1100, 9000][i]);
                *a += 1;
                *b += 5;
            }
        }
    }
    assert_eq!(w.query_changed::<u32>(before).count(), 5);
    assert_eq!(w.query_changed::<i64>(before).count(), 5);
    let before = w.change_tick();
    assert!(w.select_mut::<u32>(&[ids[0], ids[1], ids[0]]).is_err());
    assert!(w.select_pair_mut::<i64, i64>(&input).is_err());
    assert_eq!(w.query_changed::<u32>(before).count(), 0);
    assert_eq!(
        *w.select_mut::<u32>(&[new_id])?[0].as_deref().unwrap(),
        9001
    );
    Ok(())
}

#[test]
fn sparse_reader_invalidates_on_page_signature_and_generation() -> anyhow::Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let ids = world.spawn_batch((0..700).map(|i| (EntitySpawnDesc::default(), (i,))))?;
    let stale = ids[6];
    world.despawn(stale);
    let replacement = world.spawn(Default::default())?;
    assert_eq!(replacement.index, stale.index);
    world.insert_component(replacement, 99i32);
    world.insert_component(ids[0], false);
    world.remove_component::<i32>(ids[2]);
    let mut read = world.column_reader::<i32>();
    for id in [
        ids[0],
        ids[1],
        ids[2],
        replacement,
        stale,
        ids[642],
        ids[15],
        ids[16],
        ids[0],
        EntityId::INVALID,
    ] {
        assert_eq!(read(id), world.component::<i32>(id));
    }
    Ok(())
}

#[test]
fn storage_policy_sparse_is_symmetric_across_column_reader_and_select_mut() -> anyhow::Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct SparseTag(u32);
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct SparseFlag(bool);

    let mut w = World::new(Default::default(), 2)?;
    w.register_component::<SparseTag>()
        .storage(StoragePolicy::Sparse);
    w.register_component::<SparseFlag>()
        .storage(StoragePolicy::Sparse);

    let e0 = w.spawn(Default::default())?;
    let e1 = w.spawn(Default::default())?;
    let e2 = w.spawn(Default::default())?;
    w.insert_component(e0, 10i32);
    w.insert_component(e0, SparseTag(100));
    w.insert_component(e0, SparseFlag(true));
    w.insert_component(e1, 20i32);
    w.insert_component(e1, SparseTag(200));
    w.insert_component(e1, SparseFlag(false));
    w.insert_component(e2, 30i32);

    // 1. column_reader transparently reads Sparse components.
    {
        let mut reader = w.column_reader::<SparseTag>();
        assert_eq!(reader(e0), Some(&SparseTag(100)));
        assert_eq!(reader(e1), Some(&SparseTag(200)));
        assert_eq!(reader(e2), None);
    }

    // 2. select_mut transparently mutates Sparse components in caller order & rejects duplicates.
    let before = w.change_tick();
    assert!(w.select_mut::<SparseTag>(&[e0, e0]).is_err());
    for (idx, item) in w.select_mut::<SparseTag>(&[e1, e2, e0])?.into_iter().enumerate() {
        match (idx, item) {
            (0, Some(v)) => {
                assert_eq!(v.0, 200);
                v.0 += 1;
            }
            (1, None) => {}
            (2, Some(v)) => {
                assert_eq!(v.0, 100);
                v.0 += 2;
            }
            _ => panic!("unexpected sparse select_mut entry at {idx}"),
        }
    }
    assert_eq!(w.query_changed::<SparseTag>(before).count(), 2);

    // 3. select_pair_mut supports mixed (Table, Sparse) and (Sparse, Sparse) pairs.
    let before = w.change_tick();
    for pair in w.select_pair_mut::<i32, SparseTag>(&[e2, e0])?.into_iter().flatten() {
        *pair.0 += 5;
        pair.1.0 += 5;
    }
    assert_eq!(w.component::<i32>(e0), Some(&15));
    assert_eq!(w.component::<SparseTag>(e0), Some(&SparseTag(107)));
    assert_eq!(w.query_changed::<i32>(before).count(), 1);
    assert_eq!(w.query_changed::<SparseTag>(before).count(), 1);

    // 4. select_pair_with_mut supports mixed (Table, Sparse, Sparse) with selective ticking on C.
    let before = w.change_tick();
    for (a, b, c) in w
        .select_pair_with_mut::<i32, SparseTag, SparseFlag>(&[e0, e1, e2], |f| f.0)?
        .into_iter()
        .flatten()
    {
        *a += 1;
        b.0 += 1;
        if let Some(flag) = c {
            flag.0 = false;
        }
    }
    assert_eq!(w.component::<SparseFlag>(e0), Some(&SparseFlag(false)));
    assert_eq!(w.query_changed::<SparseFlag>(before).count(), 1);
    Ok(())
}
