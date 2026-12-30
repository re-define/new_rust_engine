//! Per-page disjoint `PageView` assembly and row-level tick / sparse filtering.

use super::{NodeSlice, PageStorage, RegionStorage, SyncPtr};
use crate::ecs::{archetype::Packed, pages::RowMask, resources::ResourceSlot, schedule::PageView};
use std::any::TypeId;

/// Reusable table-backed `Changed`/`Added` filter lists and per-page scratch buffers.
struct TableTickFilters {
    changed: Vec<TypeId>,
    added: Vec<TypeId>,
    changed_ptrs: Vec<SyncPtr<Packed>>,
    added_ptrs: Vec<SyncPtr<Packed>>,
}

impl TableTickFilters {
    fn from_slice(slice: &NodeSlice<'_>) -> Self {
        let changed: Vec<TypeId> = slice
            .access
            .changed
            .iter()
            .copied()
            .filter(|ty| !slice.sparse.changed.contains(ty))
            .collect();
        let added: Vec<TypeId> = slice
            .access
            .added
            .iter()
            .copied()
            .filter(|ty| !slice.sparse.added.contains(ty))
            .collect();
        let changed_cap = changed.len();
        let added_cap = added.len();
        Self {
            changed,
            added,
            changed_ptrs: Vec::with_capacity(changed_cap),
            added_ptrs: Vec::with_capacity(added_cap),
        }
    }

    fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.added.is_empty()
    }
}

/// Narrow `mask` in place to rows `0..len` satisfying `pred`.
fn retain_rows(mask: &mut RowMask, len: usize, mut pred: impl FnMut(usize) -> bool) {
    for row in 0..len {
        if mask.has(row) && !pred(row) {
            mask.set(row, false);
        }
    }
}

/// O(1) whole-system early-out if any required sparse filter set is missing or untouched.
fn sparse_filters_match_world(storage: &RegionStorage<'_>, slice: &NodeSlice<'_>) -> bool {
    let since = slice.last_run_tick;
    slice
        .sparse
        .with
        .iter()
        .all(|ty| storage.sparse.get(ty).is_some_and(|s| s.len_erased() > 0))
        && slice.sparse.changed.iter().all(|ty| {
            storage
                .sparse
                .get(ty)
                .is_some_and(|s| s.last_tick_erased() > since)
        })
        && slice.sparse.added.iter().all(|ty| {
            storage
                .sparse
                .get(ty)
                .is_some_and(|s| s.last_added_tick_erased() > since)
        })
}

unsafe fn collect_tick_columns(
    page: &PageStorage<'_>,
    types: &[TypeId],
    since: u64,
    added: bool,
    out: &mut Vec<SyncPtr<Packed>>,
) -> bool {
    out.clear();
    for &ty in types {
        let Some(ptr) = page
            .cols
            .iter()
            .find_map(|&(k, ptr)| (k == ty).then_some(ptr))
            .filter(|ptr| {
                let col = unsafe { &*ptr.0 };
                (if added { col.last_added } else { col.last }) > since
            })
        else {
            return false;
        };
        out.push(ptr);
    }
    true
}

/// Evaluate table tick filters (`Changed`/`Added`) and sparse filters (`With`/`Without`/`Changed`/`Added`)
/// for a single page. Returns `None` when the page can be skipped completely.
unsafe fn build_page_filter_mask(
    storage: &RegionStorage<'_>,
    page: &PageStorage<'_>,
    slice: &NodeSlice<'_>,
    table_filters: &mut TableTickFilters,
) -> Option<RowMask> {
    let since = slice.last_run_tick;
    if !unsafe {
        collect_tick_columns(
            page,
            &table_filters.changed,
            since,
            false,
            &mut table_filters.changed_ptrs,
        )
    } || !unsafe {
        collect_tick_columns(
            page,
            &table_filters.added,
            since,
            true,
            &mut table_filters.added_ptrs,
        )
    } {
        return None;
    }

    let len = page.ids.len();
    let mut mask = if let Some(d) = slice.domain {
        *page.active.get(d)
    } else {
        RowMask::all()
    };
    mask.truncate(len);

    for &ptr in &table_filters.changed_ptrs {
        let ticks = unsafe { &(*ptr.0).ticks };
        retain_rows(&mut mask, len, |row| ticks[row].changed > since);
    }
    for &ptr in &table_filters.added_ptrs {
        let ticks = unsafe { &(*ptr.0).ticks };
        retain_rows(&mut mask, len, |row| ticks[row].added > since);
    }
    for &ty in &slice.sparse.with {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| set.contains_erased(page.ids[row]));
    }
    for &ty in &slice.sparse.without {
        if let Some(&set) = storage.sparse.get(&ty) {
            retain_rows(&mut mask, len, |row| !set.contains_erased(page.ids[row]));
        }
    }
    for &ty in &slice.sparse.changed {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| {
            set.ticks_of_erased(page.ids[row])
                .is_some_and(|t| t.changed > since)
        });
    }
    for &ty in &slice.sparse.added {
        let &set = storage.sparse.get(&ty)?;
        retain_rows(&mut mask, len, |row| {
            set.ticks_of_erased(page.ids[row])
                .is_some_and(|t| t.added > since)
        });
    }
    mask.any().then_some(mask)
}

unsafe fn collect_table_views<'a>(
    storage: &'a RegionStorage<'_>,
    slice: &NodeSlice<'_>,
    tick: u64,
    batches: &mut Vec<PageView<'a>>,
) {
    if !sparse_filters_match_world(storage, slice) {
        return;
    }
    let access = slice.access;
    let mut table_filters = TableTickFilters::from_slice(slice);
    let needs_row_filter = !table_filters.is_empty() || !slice.sparse.is_empty();

    for page in &storage.pages {
        if slice.tables.binary_search(&page.arch_idx).is_err() {
            continue;
        }
        if let Some(d) = slice.domain
            && !page.active.get(d).any()
        {
            continue;
        }
        let filter_mask = if needs_row_filter {
            let Some(mask) =
                (unsafe { build_page_filter_mask(storage, page, slice, &mut table_filters) })
            else {
                continue;
            };
            Some(mask)
        } else {
            None
        };

        let mut view = PageView {
            ids: page.ids,
            active: slice.domain.map(|d| page.active.get(d)),
            filter_mask,
            contention: Some(page.contention),
            fragments: Some(page.fragments),
            last_run_tick: slice.last_run_tick,
            ..Default::default()
        };
        for &(ty, ptr) in &page.cols {
            if access.writes.contains(&ty) {
                let col: &'a mut Packed = unsafe { &mut *ptr.0 };
                if let Some(ref fm) = filter_mask {
                    col.write_active(tick, fm);
                } else if let Some(domain) = slice.domain {
                    col.write_active(tick, page.active.get(domain));
                } else {
                    col.write_all(tick);
                }
                view.ticks.push((ty, col.ticks.as_slice()));
                view.writes.push((ty, &mut *col.data));
            } else if access.reads.contains(&ty) {
                let col: &'a Packed = unsafe { &*ptr.0 };
                view.ticks.push((ty, col.ticks.as_slice()));
                view.reads.push((ty, &*col.data));
            }
        }
        batches.push(view);
    }
}

/// Stamp mutable resource ticks and bind read-only resources and sparse sets across all batches.
/// Mutable singleton resources (`res_writes`) cannot be aliased across multiple batches
/// simultaneously, so they are bound per batch during serial execution.
unsafe fn bind_singletons<'a>(
    storage: &'a RegionStorage<'_>,
    slice: &NodeSlice<'_>,
    tick: u64,
    batches: &mut [PageView<'a>],
) {
    let access = slice.access;
    for &ty in &access.res_writes {
        if let Some(&ptr) = storage.resources.get(&ty) {
            let slot: &mut ResourceSlot = unsafe { &mut *ptr.0 };
            slot.ticks.changed = tick;
        }
    }
    for &ty in &access.res_reads {
        if let Some(&ptr) = storage.resources.get(&ty) {
            let slot: &'a ResourceSlot = unsafe { &*ptr.0 };
            for batch in batches.iter_mut() {
                batch.res_reads.push((ty, &*slot.value));
            }
        }
    }
    for &ty in access
        .sparse_reads
        .iter()
        .chain(&slice.sparse.changed)
        .chain(&slice.sparse.added)
    {
        if let Some(&s) = storage.sparse.get(&ty) {
            for batch in batches.iter_mut() {
                if !batch.sparse_reads.iter().any(|&(k, _)| k == ty) {
                    batch.sparse_reads.push((ty, s));
                }
            }
        }
    }
}

/// Collect matching `PageView`s and bind read-only resources/sparse sets for `slice`.
pub(super) unsafe fn build_page_views<'a>(
    storage: &'a RegionStorage<'_>,
    slice: &NodeSlice<'_>,
    tick: u64,
) -> Vec<PageView<'a>> {
    let mut batches: Vec<PageView<'a>> = Vec::new();
    if slice.access.is_singleton_only() {
        batches.push(PageView {
            last_run_tick: slice.last_run_tick,
            ..Default::default()
        });
    } else {
        unsafe { collect_table_views(storage, slice, tick, &mut batches) };
    }
    unsafe { bind_singletons(storage, slice, tick, &mut batches) };
    batches
}
