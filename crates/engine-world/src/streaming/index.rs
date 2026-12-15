use super::{view::Retention, *};

/// Sorted Z/X rows bound the work to the source rectangles and
/// already resident cells. A teleport must still visit the old working set.
#[derive(Default)]
pub(crate) struct StreamIndex {
    cells: Vec<(IVec3, ChunkResidency, Retention)>,
    dirty: bool,
    resident: std::collections::BTreeSet<usize>,
    candidates: Vec<usize>,
}
impl StreamIndex {
    pub fn add(&mut self, coord: IVec3) {
        self.cells
            .push((coord, ChunkResidency::Unloaded, Retention::default()));
        self.dirty = true;
    }
    pub fn reset(&mut self, coord: IVec3) {
        if let Some(i) = self
            .resident
            .iter()
            .copied()
            .find(|&i| self.cells[i].0 == coord)
        {
            self.set(i, ChunkResidency::Unloaded);
        }
    }
    pub fn set(&mut self, i: usize, state: ChunkResidency) {
        self.cells[i].1 = state;
        if state == ChunkResidency::Unloaded {
            self.cells[i].2 = Retention::default();
            self.resident.remove(&i);
        } else {
            self.resident.insert(i);
        }
    }
    pub fn unloaded(&self) -> u32 {
        (self.cells.len() - self.resident.len()) as u32
    }
    pub fn visit(
        &mut self,
        plan: &StreamPlan,
        dt: Option<f32>,
        extra: &[DVec3],
        mut visit: impl FnMut(Transition),
    ) {
        let cfg = &plan.cfg;
        let sources = plan.sources;
        let mut consider = |i, (p, current, hold): &mut (IVec3, ChunkResidency, Retention)| {
            let mut demand = plan.demand(*p, *current, extra);
            hold.apply(*current, &mut demand, cfg, dt);
            if *current != demand.state {
                visit(Transition::new(i, *p, *current, demand));
            }
        };
        if self.dirty {
            self.cells.sort_unstable_by_key(|(p, _, _)| (p.z, p.x, p.y));
            self.resident = self
                .cells
                .iter()
                .enumerate()
                .filter_map(|(i, (_, s, _))| (*s != ChunkResidency::Unloaded).then_some(i))
                .collect();
            self.dirty = false;
        }
        let size = f64::from(cfg.chunk_size_m);
        let radius = |r: f32| (f64::from(r) / size).ceil() as i32;
        let r = radius(plan.search_radius());
        let width = (r as usize).saturating_mul(2).saturating_add(1);
        // Dense traversal is faster on a small map and caps pathological radii.
        if self.cells.len() <= width.saturating_mul(width).saturating_mul(4).max(4096) {
            for (i, cell) in self.cells.iter_mut().enumerate() {
                consider(i, cell);
            }
            return;
        }
        self.candidates.clear();
        self.candidates.extend(self.resident.iter().copied());
        let view = chunk_coord(sources.view, cfg.chunk_size_m);
        let predicted = chunk_coord(sources.predicted, cfg.chunk_size_m);
        let sim = chunk_coord(sources.simulation, cfg.chunk_size_m);
        let windows = [
            (view, r),
            (predicted, r),
            (sim, radius(cfg.active_radius_m)),
        ];
        for (c, rad) in windows.into_iter().chain(extra.iter().map(|&origin| {
            (
                chunk_coord(origin, cfg.chunk_size_m),
                radius(cfg.active_radius_m),
            )
        })) {
            let left = c.x.saturating_sub(rad);
            let right = c.x.saturating_add(rad);
            for z in c.z.saturating_sub(rad)..=c.z.saturating_add(rad) {
                let start = self
                    .cells
                    .partition_point(|(p, _, _)| (p.z, p.x) < (z, left));
                let count =
                    self.cells[start..].partition_point(|(p, _, _)| (p.z, p.x) <= (z, right));
                self.candidates.extend(start..start + count);
            }
        }
        self.candidates.sort_unstable();
        self.candidates.dedup();
        for &i in &self.candidates {
            consider(i, &mut self.cells[i]);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Transition {
    pub index: usize,
    pub coord: IVec3,
    pub current: ChunkResidency,
    pub desired: ChunkResidency,
    pub priority: u16,
    pub distance: f64,
}
impl Transition {
    pub(super) fn new(index: usize, coord: IVec3, current: ChunkResidency, demand: Demand) -> Self {
        use ChunkResidency::*;
        let desired = demand.state;
        // Collision changes are urgent. Cover holes ahead of speculative detail
        // upgrades. Use the same ordering for I/O admission and publication.
        let priority = match (current, desired) {
            (_, ActiveSim) => u16::MAX,
            (ActiveSim, _) => 62_000,
            (Unloaded, LoadedDormant) if demand.gain > 0.5 => 57_000,
            (Unloaded, ProxyOnly) if demand.gain > 0.5 => 52_000,
            (_, LoadedDormant) => 48_000,
            (Unloaded, _) => 8_000,
            (_, ProxyOnly) => 4_000,
            (_, Unloaded) => 1_000,
        };
        Self {
            index,
            coord,
            current,
            desired,
            priority,
            distance: demand.distance_sq * (1. - 0.65 * demand.gain),
        }
    }
    pub fn toggle(self) -> bool {
        self.current >= ChunkResidency::LoadedDormant
            && self.desired >= ChunkResidency::LoadedDormant
    }
    pub fn cold(self) -> bool {
        self.current == ChunkResidency::Unloaded
    }
    pub fn needs_rows(self, source: &ChunkSource) -> bool {
        if self.desired == ChunkResidency::Unloaded || self.toggle() {
            return false;
        }
        if !self.cold()
            && let ChunkSource::Memory(bp) = source
        {
            return if self.desired == ChunkResidency::ProxyOnly {
                !bp.proxy_entities.is_empty()
            } else {
                !bp.detail_entities.is_empty()
            };
        }
        true
    }
}
