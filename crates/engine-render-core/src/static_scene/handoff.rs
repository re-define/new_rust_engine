//! Presentation history for reversible transitions between complete tree cuts.
//! A cut still has one owner per original leaf. Only camera visibility may
//! draw the previous coverage briefly. Shadows and ray queries use the target.
use super::{StaticFrame, StaticPage};
use engine_core::time::FrameTime;
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};
#[cfg(test)]
mod tests;

const SECONDS: f32 = 0.15;
const NONE: u32 = u32::MAX;

#[derive(Default, Clone)]
pub(crate) struct Overlap {
    /// Page index in the target snapshot and its complementary coverage code.
    pub incoming: Vec<(usize, u8)>,
    pub outgoing: Vec<(Arc<StaticPage>, u8)>,
}

// Dense lookup by immutable local page number. Clear only the previously
// selected set when rotating the two cuts, never the entire world directory.
#[derive(Default)]
struct Cut {
    slots: Vec<u32>,
    owners: Vec<u32>,
    selected: Vec<u32>,
    aggregates: Vec<u32>,
}
impl Cut {
    fn fill(&mut self, pages: &[Arc<StaticPage>], frame: &StaticFrame) {
        self.slots.resize(pages.len(), NONE);
        self.owners.resize(pages.len(), NONE);
        for id in self.selected.drain(..) {
            self.slots[id as usize] = NONE;
            for &i in &pages[id as usize].sources {
                self.owners[i as usize] = NONE;
            }
        }
        self.aggregates.clear();
        for (slot, page) in frame.pages.iter().enumerate() {
            self.selected.push(page.id);
            self.slots[page.id as usize] = slot as u32;
            if page.is_aggregate() {
                self.aggregates.push(page.id);
                for &i in &page.sources {
                    self.owners[i as usize] = page.id;
                }
            }
        }
    }
    fn contains(&self, id: u32) -> bool {
        self.slots[id as usize] != NONE
    }
    fn owner(&self, leaf: u32) -> u32 {
        if self.contains(leaf) {
            leaf
        } else {
            self.owners[leaf as usize]
        }
    }
}

struct Change {
    children: Vec<u32>,
    // Fraction of pixels owned by parent. Keep it through direction changes.
    amount: f32,
}

#[derive(Default)]
pub(crate) struct Handoffs {
    directory: Weak<StaticPage>,
    previous: Cut,
    next: Cut,
    active: BTreeMap<u32, Change>,
}
impl Handoffs {
    pub fn advance(&mut self, pages: &[Arc<StaticPage>], frame: &mut StaticFrame, time: FrameTime) {
        let Some(first) = pages.first() else {
            *self = Self::default();
            return;
        };
        if !self.directory.ptr_eq(&Arc::downgrade(first)) {
            *self = Self {
                directory: Arc::downgrade(first),
                ..Self::default()
            };
        }
        self.next.fill(pages, frame);
        if time.resets_history() || self.previous.selected.is_empty() {
            self.active.clear();
        } else {
            self.discover(pages);
            // Paused views still move. A deliberate fixed-view warmup also
            // needs to converge without advancing any gameplay time.
            let dt = time.input.view_dt();
            let step = if dt > 0. {
                dt
            } else {
                engine_core::time::FIXED_DT
            };
            self.emit(pages, frame, (step / SECONDS).min(0.25));
        }
        std::mem::swap(&mut self.previous, &mut self.next);
    }

    fn discover(&mut self, pages: &[Arc<StaticPage>]) {
        // Node sets in a tree are nested or disjoint. Starting at the larger
        // side handles split, merge and aggregate-to-aggregate with one rule.
        for (a, b, amount) in [
            (&self.previous, &self.next, 1.),
            (&self.next, &self.previous, 0.),
        ] {
            for &parent in &a.aggregates {
                if b.contains(parent) || self.active.contains_key(&parent) {
                    continue;
                }
                let leaves = &pages[parent as usize].sources;
                let mut children = Vec::new();
                for &leaf in leaves {
                    let other = b.owner(leaf);
                    if other == NONE {
                        children.clear();
                        break;
                    }
                    let n = pages[other as usize].sources.len();
                    if (n, other) >= (leaves.len(), parent) {
                        children.clear();
                        break;
                    }
                    children.push(other);
                }
                if children.is_empty() {
                    continue;
                }
                children.sort_unstable();
                children.dedup();
                let covered: usize = children
                    .iter()
                    .map(|&i| pages[i as usize].sources.len().max(1))
                    .sum();
                if covered == leaves.len() {
                    self.active.insert(parent, Change { children, amount });
                }
            }
        }
    }

    fn emit(&mut self, pages: &[Arc<StaticPage>], frame: &mut StaticFrame, step: f32) {
        let target = &self.next;
        self.active.retain(|&parent, t| {
            if target.contains(parent) {
                t.amount += step;
            } else if t.children.iter().all(|&id| target.contains(id)) {
                t.amount -= step;
            } else {
                // Coverage changed again or left the view. Never mask a page
                // unless its complete complementary set will also be drawn.
                return false;
            }
            // Ease both endpoints without losing the phase on reversal.
            let x = t.amount.clamp(0., 1.);
            // Check the continuous phase before rounding. At 240 Hz the first
            // eased step is less than half a quantization level.
            if x <= 1e-6 || x >= 1. - 1e-6 {
                return false;
            }
            let threshold = (x * x * (3. - 2. * x) * 128.).round().clamp(1., 127.) as u8;
            let overlap = frame.overlap.get_or_insert_with(Default::default);
            let mut add = |id: u32, code: u8| {
                let index = target.slots[id as usize];
                if index == NONE {
                    overlap.outgoing.push((pages[id as usize].clone(), code));
                } else {
                    overlap.incoming.push((index as usize, code));
                }
            };
            add(parent, threshold | 128);
            for &id in &t.children {
                add(id, threshold);
            }
            true
        });
    }
}
