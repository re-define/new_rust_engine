//! Presentation history for reversible tree cuts and the edge of render residency.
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

// Reserve up to one extra row per eight selected static rows. Small scenes
// keep headroom for a sudden cut. Teleports never duplicate the whole world.
// GPU Scene also enforces its physical instance and visibility limits.
fn extra_budget(selected: usize) -> usize {
    selected.div_ceil(8).clamp(4096, 16_384)
}

pub use engine_assets::StaticOverlap as Overlap;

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
    fn uncovered(&self, page: &StaticPage) -> bool {
        page.source_ids().iter().all(|&id| self.owner(id) == NONE)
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
pub struct Handoffs {
    directory: Weak<StaticPage>,
    archive_meshes:
        std::collections::HashMap<engine_core::AssetId, Arc<engine_assets::StreamedMeshLease>>,
    previous: Cut,
    next: Cut,
    active: BTreeMap<u32, Change>,
    boundary: BTreeMap<u32, f32>,
}
impl Handoffs {
    pub fn advance(
        &mut self,
        pages: &[Arc<StaticPage>],
        frame: &mut StaticFrame,
        time: FrameTime,
        visible: impl Fn(&StaticPage) -> bool,
    ) {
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
        if time.resets_history() || (self.previous.selected.is_empty() && self.boundary.is_empty())
        {
            self.active.clear();
            self.boundary.clear();
        } else {
            self.discover(pages);
            // Paused views still move. A deliberate fixed-view warmup also
            // needs to converge without advancing any gameplay time.
            let step = if time.input.mode() == engine_core::time::TimeMode::Warmup {
                engine_core::time::FIXED_DT
            } else {
                time.input.view_dt()
            };
            let step = (step / SECONDS).min(0.25);
            let budget = self.emit(pages, frame, step, &visible);
            self.emit_boundary(pages, frame, step, visible);
            if let Some(edge) = &mut frame.boundary {
                frame.clipped_transitions |= self.trim_boundary(edge, budget);
            }
        }
        self.pin_transitions(pages, frame);
        std::mem::swap(&mut self.previous, &mut self.next);
    }

    fn pin_transitions(&mut self, pages: &[Arc<StaticPage>], frame: &mut StaticFrame) {
        // A transition can be invisible for one frame and return during a pan.
        // Carry its source lease even if no outgoing rows were emitted this time.
        if !self.archive_meshes.is_empty() {
            let mut pin = |id: u32| {
                let key = pages[id as usize].mesh;
                if let Some(lease) = self.archive_meshes.get(&key) {
                    frame
                        .archive_meshes
                        .entry(key)
                        .or_insert_with(|| Arc::clone(lease));
                }
            };
            for (&id, change) in &self.active {
                pin(id);
                for &child in &change.children {
                    pin(child);
                }
            }
            for &id in self.boundary.keys() {
                pin(id);
            }
        }
        self.archive_meshes.clone_from(&frame.archive_meshes);
    }

    fn discover(&mut self, pages: &[Arc<StaticPage>]) {
        // Node sets in a tree are nested or disjoint. Starting at the larger
        // side handles split, merge and aggregate-to-aggregate with one rule.
        for (a, b, amount) in [
            (&self.previous, &self.next, 1.),
            (&self.next, &self.previous, 0.),
        ] {
            // An entry/exit is single-sided only if the other cut has no
            // owner for ANY of its leaves. As soon as another image of the
            // same surface takes over, give the paired transition priority.
            for &id in &a.selected {
                if !b.contains(id) {
                    if b.uncovered(&pages[id as usize]) {
                        self.boundary.entry(id).or_insert(amount);
                    } else {
                        self.boundary.remove(&id);
                    }
                }
            }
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

    fn emit(
        &mut self,
        pages: &[Arc<StaticPage>],
        frame: &mut StaticFrame,
        step: f32,
        visible: &impl Fn(&StaticPage) -> bool,
    ) -> usize {
        let mut budget = extra_budget(frame.row_count);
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
            let Some(threshold) = threshold(t.amount) else {
                return false;
            };
            // Advance phase outside the view too. A fast pan can expose the
            // group again mid-fade. Reject only if neither cut intersects.
            if !visible(&pages[parent as usize])
                && !t.children.iter().any(|&id| visible(&pages[id as usize]))
            {
                return true;
            }
            // Commit a whole replacement group or leave the new cut fully
            // opaque. An oversized group must not cancel unrelated fades.
            let cost = if target.contains(parent) {
                t.children
                    .iter()
                    .map(|&id| pages[id as usize].rows.len())
                    .sum()
            } else {
                pages[parent as usize].rows.len()
            };
            let Some(remaining) = budget.checked_sub(cost) else {
                frame.clipped_transitions = true;
                return false;
            };
            budget = remaining;
            let overlap = frame.overlap.get_or_insert_with(Default::default);
            overlap.paired = true;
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
        budget
    }

    // Arrivals need no extra rows. Under pressure retire only the least
    // covered departing pages, and never resurrect a retired outgoing mask.
    fn trim_boundary(&mut self, edge: &mut Overlap, mut budget: usize) -> bool {
        let cost: usize = edge.outgoing.iter().map(|(p, _)| p.rows.len()).sum();
        if cost <= budget {
            return false;
        }
        edge.outgoing
            .sort_unstable_by_key(|(p, c)| (std::cmp::Reverse(*c), p.id));
        edge.outgoing.retain(|(page, _)| {
            if let Some(rest) = budget.checked_sub(page.rows.len()) {
                budget = rest;
                true
            } else {
                self.boundary.remove(&page.id);
                false
            }
        });
        true
    }

    fn emit_boundary(
        &mut self,
        pages: &[Arc<StaticPage>],
        frame: &mut StaticFrame,
        step: f32,
        visible: impl Fn(&StaticPage) -> bool,
    ) {
        let target = &self.next;
        self.boundary.retain(|&id, amount| {
            let slot = target.slots[id as usize];
            let page = &pages[id as usize];
            if !visible(page) {
                return false;
            }
            if slot != NONE {
                *amount += step;
            } else if target.uncovered(page) {
                *amount -= step;
            } else {
                // An aggregate returned before its previous leaves retired.
                return false;
            }
            let Some(code) = threshold(*amount) else {
                return false;
            };
            let edge = frame.boundary.get_or_insert_with(Default::default);
            if slot == NONE {
                edge.outgoing.push((page.clone(), code | 128));
            } else {
                edge.incoming.push((slot as usize, code | 128));
            }
            true
        });
    }
}

// Ease both endpoints without losing the phase on reversal. At 240 Hz
// the first eased step is smaller than half a quantization level.
pub fn threshold(x: f32) -> Option<u8> {
    (x > 1e-6 && x < 1. - 1e-6)
        .then(|| (x * x * (3. - 2. * x) * 128.).round().clamp(1., 127.) as u8)
}
