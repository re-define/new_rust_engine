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
pub(super) const MAX_ROWS: usize = 512;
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
    /// Live page directory length, including holes reserved to keep neighbors stable.
    pub page_slots: usize,
}
#[derive(Default)]
struct Owner {
    pages: Vec<usize>,
    space: Vec<usize>,
}

/// Two bits per stable page slot. Iteration order is identical to scanning the
/// page vector, including after a streamed cell leaves holes and reuses slots.
#[derive(Default)]
struct PageDirectory(Vec<[u64; 2]>);

impl PageDirectory {
    fn insert(&mut self, page: usize) {
        let word = page / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, [0; 2]);
        }
        self.0[word][0] |= 1 << (page % 64);
    }

    fn active(&mut self, page: usize, active: bool) {
        let word = &mut self.0[page / 64][1];
        let bit = 1 << (page % 64);
        if active {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }

    fn remove(&mut self, page: usize) {
        let keep = !(1 << (page % 64));
        for bits in &mut self.0[page / 64] {
            *bits &= keep;
        }
    }

    fn truncate(&mut self, slots: usize) {
        self.0.truncate(slots.div_ceil(64));
        if self.0.capacity() > 4 * self.0.len().max(8) {
            self.0.shrink_to(8);
        }
    }

    fn indices(&self, active: bool) -> impl Iterator<Item = usize> {
        self.0.iter().enumerate().flat_map(move |(i, bits)| {
            let mut word = bits[usize::from(active)];
            std::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                Some(64 * i + bit)
            })
        })
    }
}

#[derive(Default)]
pub(super) struct Archetype {
    pub layout: Vec<ColumnSpec>,
    keys: Arc<[TypeId]>,
    pub pages: Vec<Table>,
    directory: PageDirectory,
    pub entered: u64,
    capacity: usize,
    cells: HashMap<IVec3, Owner>,
    runtime: Owner,
    free: Vec<usize>,
    // Payloads are separate from stable page indices. A staging cell can
    // borrow a cleared page without exposing a row to any world query.
    cache: Vec<Table>,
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
        self.directory.indices(false).map(|i| &self.pages[i])
    }
    pub fn active_pages(&self) -> impl Iterator<Item = &Table> {
        self.directory.indices(true).map(|i| &self.pages[i])
    }
    pub fn live_pages_mut(&mut self, active: bool) -> impl Iterator<Item = &mut Table> {
        let mut pages = self.pages.iter_mut();
        let mut offset = 0;
        self.directory.indices(active).map(move |i| {
            let page = pages.nth(i - offset).unwrap();
            offset = i + 1;
            page
        })
    }
    pub fn set_activity(&mut self, page: usize, row: usize, activity: crate::SystemActivity) {
        let masks = &mut self.pages[page].active;
        let was_active = masks.get(crate::SimulationDomain::Any).has(row);
        masks.set(row, activity);
        if was_active != activity.any() {
            self.directory.active(
                page,
                activity.any() || masks.get(crate::SimulationDomain::Any).any(),
            );
        }
    }
    fn take_page(&mut self, cell: Option<IVec3>, full: bool) -> Table {
        let reserve = if full { self.capacity } else { 0 };
        let mut page = self.cache.pop().unwrap_or_else(|| {
            let mut p = Table {
                ids: Vec::with_capacity(reserve),
                ..Default::default()
            };
            p.cols.keys = self.keys.clone();
            p.cols.data = self
                .layout
                .iter()
                .map(|&(_, create, _)| Packed::new(create(reserve), reserve))
                .collect();
            p
        });
        page.owner = cell;
        page
    }
    pub fn staging_page(&mut self, cell: IVec3, full: bool) -> Table {
        self.take_page(Some(cell), full)
    }
    pub fn page_capacity(&self) -> usize {
        self.capacity
    }
    fn install(&mut self, page: Table, pending_rows: usize) -> usize {
        let owner = match page.owner {
            Some(k) => self.cells.entry(k).or_default(),
            None => &mut self.runtime,
        };
        let open = page.ids.len() + pending_rows < self.capacity;
        let index = if let Some(i) = self.free.pop() {
            self.pages[i] = page;
            i
        } else {
            self.pages.push(page);
            self.pages.len() - 1
        };
        owner.pages.push(index);
        self.directory.insert(index);
        if open {
            owner.space.push(index);
        }
        index
    }
    pub fn allocate(&mut self, loc: &EntityLocation) -> (usize, usize) {
        let cell = loc.is_authored().then_some(loc.chunk_coord());
        let owner = match cell {
            Some(k) => self.cells.get_mut(&k),
            None => Some(&mut self.runtime),
        };
        if let Some(owner) = owner
            && let Some(&index) = owner.space.last()
        {
            let row = self.pages[index].ids.len();
            debug_assert!(row < self.capacity);
            if row + 1 == self.capacity {
                owner.space.pop();
            }
            return (index, row);
        }
        let full = match cell {
            Some(k) => self.cells.contains_key(&k),
            None => !self.runtime.pages.is_empty(),
        };
        let page = self.take_page(cell, full);
        let index = self.install(page, 1);
        (index, 0)
    }
    pub fn publish(
        &mut self,
        mut page: Table,
        table: usize,
        registry: &mut EntityRegistry,
        tick: u64,
    ) {
        self.entered = tick;
        debug_assert!(page.owner.is_some() && !page.ids.is_empty());
        debug_assert_eq!(page.cols.keys, self.keys);
        let table = u16::try_from(table).expect("archetype count fits in u16");
        for c in &mut page.cols.data {
            c.publish(page.ids.len(), tick);
        }
        let index = self.install(page, 0);
        for (row, id) in self.pages[index].ids.iter().enumerate() {
            let loc = &mut registry.locations[id.index as usize];
            loc.table = table;
            loc.page = index as u32;
            loc.table_row = row as u16;
        }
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
        self.directory
            .active(id, page.active.get(crate::SimulationDomain::Any).any());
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
    pub fn cache_empty(&mut self, mut page: Table) {
        if self.capacity == 1 || self.cache.len() == KEEP_EMPTY {
            return;
        }
        page.ids.clear();
        for col in &mut page.cols.data {
            col.reset();
        }
        page.active = ActivityMasks::default();
        page.owner = None;
        page.fragments = HashMap::new();
        page.contention_mask.reset();
        self.cache.push(page);
    }
    fn recycle(&mut self, index: usize) {
        self.directory.remove(index);
        let page = std::mem::take(&mut self.pages[index]);
        self.cache_empty(page);
        self.free.push(index);
        // A complete unload must not keep scanning a directory sized to the
        // largest past cell. Never move live slots held by neighbors.
        if self.free.len() == self.pages.len() {
            self.free.clear();
            self.pages.clear();
            self.directory.truncate(0);
            if self.pages.capacity() > KEEP_EMPTY * 4 {
                self.pages.shrink_to(KEEP_EMPTY);
                self.free.shrink_to(KEEP_EMPTY);
            }
        }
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
        // A persistent actor can outlive a large streamed population.
        // Release unused tail slots without moving any still-referenced page.
        if self.free.len() > KEEP_EMPTY * 4 && self.free.len() > self.pages.len() / 2 {
            let end = self
                .pages
                .iter()
                .rposition(|p| !p.ids.is_empty())
                .map_or(0, |i| i + 1);
            if end <= self.pages.len() / 2 {
                self.pages.truncate(end);
                self.directory.truncate(end);
                self.pages.shrink_to(end.max(KEEP_EMPTY));
                self.free.retain(|&i| i < end);
                self.free.shrink_to(end.max(KEEP_EMPTY));
            }
        }
    }
    pub fn add_stats(&self, out: &mut PageStats) {
        out.runtime_pages += self.runtime.pages.len();
        out.cell_pages += self.cells.values().map(|o| o.pages.len()).sum::<usize>();
        out.cached_pages += self.cache.len();
        out.page_slots += self.pages.len();
        for p in self.live_pages() {
            out.rows += p.ids.len();
            out.active += p
                .active
                .get(crate::SimulationDomain::Any)
                .indices(p.ids.len(), false)
                .count();
        }
    }
}
