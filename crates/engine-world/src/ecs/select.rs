//! Gather typed columns in caller order. A sparse mover or
//! pose work list must not scan inactive entities or borrow stale generations.
use super::{
    archetype::{Packed, Table, values_mut},
    *,
};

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

impl World {
    /// Reuse a typed page slice for sparse, read-only work lists. Every lookup
    /// still validates the entity generation. The borrow prevents relocation.
    pub fn column_reader<'a, T: Component>(&'a self) -> impl FnMut(EntityId) -> Option<&'a T> {
        let mut last = (0, 0);
        let mut values: &[T] = &[];
        move |id| {
            let loc = self.registry.location(id)?;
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
    pub fn select_mut<T: Component>(
        &mut self,
        ids: &[EntityId],
    ) -> anyhow::Result<Vec<Option<&mut T>>> {
        let mut out = Vec::with_capacity(ids.len());
        out.resize_with(ids.len(), || None);
        self.visit_selected(ids, &[TypeId::of::<T>()], |page, rows, tick| {
            let Some(col) = page.cols.get_mut(TypeId::of::<T>()) else {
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
    pub fn select_pair_mut<A: Component, B: Component>(
        &mut self,
        ids: &[EntityId],
    ) -> anyhow::Result<Vec<Option<(&mut A, &mut B)>>> {
        anyhow::ensure!(
            TypeId::of::<A>() != TypeId::of::<B>(),
            "duplicate component in mutable selection"
        );
        let mut out = Vec::with_capacity(ids.len());
        out.resize_with(ids.len(), || None);
        self.visit_selected(
            ids,
            &[TypeId::of::<A>(), TypeId::of::<B>()],
            |page, rows, tick| {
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
            },
        )?;
        Ok(out)
    }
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
