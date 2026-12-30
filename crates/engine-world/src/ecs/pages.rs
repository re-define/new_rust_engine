//! Allocation and lifetime are independent of the cached signature query plan.
//! A page never mixes a streamed layer with the runtime pool or another cell.
use super::{
    archetype::{ColumnSpec, Packed, Table},
    changes::{Changes, ComponentTicks},
    *,
};
use crate::world::{EntityLocation, EntityRegistry};
use glam::IVec3;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct ActivityMasks([RowMask; 5]);
impl ActivityMasks {
    pub fn get(&self, domain: crate::SimulationDomain) -> &RowMask {
        &self.0[domain as usize]
    }
    pub fn set(&mut self, i: usize, a: crate::SystemActivity) {
        for (mask, on) in self
            .0
            .iter_mut()
            .zip([a.any(), a.physics, a.animation, a.mover, a.ai])
        {
            mask.set(i, on);
        }
    }
    pub fn swap_remove(&mut self, i: usize, last: usize) {
        for mask in &mut self.0 {
            mask.set(i, mask.has(last));
            mask.set(last, false);
        }
    }
}

const PAGE_BYTES: usize = 32 * 1024;
const MAX_ROWS: usize = 512;
const KEEP_EMPTY: usize = 8;
#[derive(Clone, Copy, Default)]
pub(super) struct RowMask([u64; MAX_ROWS / 64]);
impl RowMask {
    pub fn all() -> Self {
        Self([u64::MAX; MAX_ROWS / 64])
    }
    pub fn has(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    pub fn set(&mut self, i: usize, on: bool) {
        let bit = 1 << (i % 64);
        if on {
            self.0[i / 64] |= bit;
        } else {
            self.0[i / 64] &= !bit;
        }
    }
    pub fn any(&self) -> bool {
        self.0.iter().any(|&w| w != 0)
    }
    pub fn truncate(&mut self, len: usize) {
        let full_words = len / 64;
        let rem = len % 64;
        if full_words < self.0.len() {
            if rem != 0 {
                self.0[full_words] &= (1u64 << rem) - 1;
                for w in &mut self.0[full_words + 1..] {
                    *w = 0;
                }
            } else {
                for w in &mut self.0[full_words..] {
                    *w = 0;
                }
            }
        }
    }
    pub fn full(&self, len: usize) -> bool {
        self.0[..len / 64].iter().all(|&w| w == u64::MAX)
            && (len.is_multiple_of(64) || self.0[len / 64].trailing_ones() as usize >= len % 64)
    }
    pub fn indices(self, len: usize, all: bool) -> impl Iterator<Item = usize> {
        let words = len.div_ceil(64);
        let mut word_idx = 0usize;
        let mut bits = if words > 0 {
            if all { u64::MAX } else { self.0[0] }
        } else {
            0
        };
        std::iter::from_fn(move || {
            loop {
                if bits != 0 {
                    let row = 64 * word_idx + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if row < len {
                        return Some(row);
                    }
                    bits = 0;
                }
                word_idx += 1;
                if word_idx >= words {
                    return None;
                }
                bits = if all { u64::MAX } else { self.0[word_idx] };
            }
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PageStats {
    pub rows: usize,
    pub active: usize,
    pub runtime_pages: usize,
    pub cell_pages: usize,
    pub cached_pages: usize,
}
#[derive(Default)]
struct Owner {
    pages: Vec<usize>,
    space: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Archetype {
    pub layout: Vec<ColumnSpec>,
    keys: Arc<[TypeId]>,
    pub pages: Vec<Table>,
    pub entered: u64,
    capacity: usize,
    cells: HashMap<IVec3, Owner>,
    runtime: Owner,
    free: Vec<usize>,
}
impl Archetype {
    pub fn new(layout: Vec<ColumnSpec>) -> Self {
        let bytes = std::mem::size_of::<EntityId>()
            + layout
                .iter()
                .map(|s| s.2 + std::mem::size_of::<ComponentTicks>())
                .sum::<usize>();
        // Power-of-two page sizes keep Vec growth bounded and avoid allocating an
        // entire page for each sparsely populated cell.
        let rows = (PAGE_BYTES / bytes).clamp(1, MAX_ROWS);
        let capacity = 1 << rows.ilog2();
        Self {
            keys: layout.iter().map(|s| s.0).collect(),
            layout,
            capacity,
            ..Default::default()
        }
    }
    pub fn has(&self, key: TypeId) -> bool {
        self.layout.binary_search_by_key(&key, |s| s.0).is_ok()
    }
    pub fn has_cell_pages(&self, cell: IVec3) -> bool {
        self.cells.contains_key(&cell)
    }
    pub fn has_runtime_pages(&self) -> bool {
        !self.runtime.pages.is_empty()
    }
    pub fn live_pages(&self) -> impl Iterator<Item = &Table> {
        self.pages.iter().filter(|p| !p.ids.is_empty())
    }
    pub fn live_pages_mut(&mut self) -> impl Iterator<Item = &mut Table> {
        self.pages.iter_mut().filter(|p| !p.ids.is_empty())
    }
    pub fn allocate(&mut self, loc: &EntityLocation) -> (usize, usize) {
        let cell = loc.is_authored().then_some(loc.chunk_coord());
        let owner = match cell {
            Some(k) => self.cells.entry(k).or_default(),
            None => &mut self.runtime,
        };
        let index = if let Some(&page) = owner.space.last() {
            page
        } else {
            let page = self.free.pop().unwrap_or_else(|| {
                let index = self.pages.len();
                self.pages.push(Table::default());
                index
            });
            let t = &mut self.pages[page];
            if t.cols.data.is_empty() {
                // Keep the first page of a sparse cell lazy. Once the owner
                // fills a page, size the following columns in one allocation.
                let reserve = if owner.pages.is_empty() {
                    0
                } else {
                    self.capacity
                };
                t.ids = Vec::with_capacity(reserve);
                t.cols.keys = self.keys.clone();
                t.cols.data = self
                    .layout
                    .iter()
                    .map(|&(_, create, _)| Packed::new(create(reserve), reserve))
                    .collect();
            }
            t.owner = cell;
            owner.pages.push(page);
            owner.space.push(page);
            page
        };
        let row = self.pages[index].ids.len();
        debug_assert!(row < self.capacity);
        if row + 1 == self.capacity {
            owner.space.pop();
        }
        (index, row)
    }
    pub fn publish(
        &mut self,
        mut page: Table,
        table: usize,
        registry: &mut EntityRegistry,
        tick: u64,
    ) {
        self.entered = tick;
        let coord = page.owner.expect("staged cells always own their pages");
        let owner = self.cells.entry(coord).or_default();
        let index = self.free.pop().unwrap_or_else(|| {
            self.pages.push(Table::default());
            self.pages.len() - 1
        });
        owner.pages.push(index);
        if page.ids.len() < self.capacity {
            owner.space.push(index);
        }
        for id in &page.ids {
            let loc = &mut registry.locations[id.index as usize];
            loc.table = u16::try_from(table).expect("archetype count fits in u16");
            loc.page = index as u32;
        }
        debug_assert_eq!(page.cols.keys, self.keys);
        page.cols.keys = self.keys.clone();
        for c in &mut page.cols.data {
            c.write_all(tick);
            c.last_added = tick;
            for t in &mut c.ticks {
                t.added = tick;
            }
        }
        self.pages[index] = page;
    }
    pub fn remove_id(&mut self, loc: &EntityLocation, registry: &mut EntityRegistry) {
        let id = loc.page as usize;
        let page = &mut self.pages[id];
        let owner = match page.owner {
            Some(k) => self.cells.get_mut(&k).unwrap(),
            None => &mut self.runtime,
        };
        let full = page.ids.len() == self.capacity;
        page.remove_id(loc.table_row as usize, registry);
        if page.ids.is_empty() {
            if !full {
                owner.space.retain(|&i| i != id);
            }
            owner.pages.retain(|&i| i != id);
            if owner.pages.is_empty()
                && let Some(k) = page.owner
            {
                self.cells.remove(&k);
            }
            self.recycle(id);
        } else if full {
            owner.space.push(id);
        }
    }
    fn recycle(&mut self, index: usize) {
        let t = &mut self.pages[index];
        if self.free.len() >= KEEP_EMPTY {
            *t = Table::default();
        } else {
            // Only retained pages need explicit clearing. Single-row
            // removals have already erased the last entry at this point.
            for col in &mut t.cols.data {
                col.data.clear_rows();
                col.ticks.clear();
                col.last = 0;
                col.last_added = 0;
            }
            t.active = ActivityMasks::default();
            t.owner = None;
            t.fragments.clear();
            t.contention_mask.reset();
        }
        self.free.push(index);
    }
    pub fn retire(&mut self, cell: IVec3, registry: &mut EntityRegistry, changes: &mut Changes) {
        let Some(owner) = self.cells.remove(&cell) else {
            return;
        };
        let tick = changes.advance();
        for index in owner.pages {
            let page = &mut self.pages[index];
            for &key in page.cols.keys.iter() {
                changes.remove_batch(key, &page.ids, tick);
            }
            for id in page.ids.drain(..) {
                let loc = &mut registry.locations[id.index as usize];
                debug_assert!(loc.is_authored() && loc.chunk_coord() == cell);
                loc.table = 0;
                loc.page = 0;
                loc.table_row = 0;
            }
            self.recycle(index);
        }
    }
    pub fn add_stats(&self, out: &mut PageStats) {
        out.runtime_pages += self.runtime.pages.len();
        out.cell_pages += self.cells.values().map(|o| o.pages.len()).sum::<usize>();
        for p in &self.pages {
            out.cached_pages += usize::from(p.ids.is_empty() && !p.cols.data.is_empty());
            out.rows += p.ids.len();
            out.active += p
                .active
                .get(crate::SimulationDomain::Any)
                .indices(p.ids.len(), false)
                .count();
        }
    }
}
