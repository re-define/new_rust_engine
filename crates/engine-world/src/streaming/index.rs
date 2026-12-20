use super::{view::Retention, *};

struct Cell {
    coord: IVec3,
    state: ChunkResidency,
    activity: SystemActivity,
    hold: Retention,
}

/// Sorted Z/X rows bound the work to the source rectangles and
/// already resident cells. A teleport must still visit the old working set.
#[derive(Default)]
pub(crate) struct StreamIndex {
    cells: Vec<Cell>,
    dirty: bool,
    resident: std::collections::BTreeSet<usize>,
    candidates: Vec<usize>,
}
impl StreamIndex {
    pub fn add(&mut self, coord: IVec3) {
        self.cells.push(Cell {
            coord,
            state: ChunkResidency::Unloaded,
            activity: Default::default(),
            hold: Default::default(),
        });
        self.dirty = true;
    }
    pub fn reset(&mut self, coord: IVec3) {
        if let Some(i) = self
            .resident
            .iter()
            .copied()
            .find(|&i| self.cells[i].coord == coord)
        {
            self.set(i, ChunkResidency::Unloaded, SystemActivity::NONE);
        }
    }
    pub fn set(&mut self, i: usize, state: ChunkResidency, activity: SystemActivity) {
        self.cells[i].state = state;
        self.cells[i].activity = activity;
        if state == ChunkResidency::Unloaded {
            self.cells[i].hold = Retention::default();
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
        weighted_sources: &[StreamingSource],
        mut visit: impl FnMut(Transition),
    ) {
        let cfg = &plan.cfg;
        let sources = plan.sources;
        let mut consider = |i, c: &mut Cell| {
            let mut demand =
                plan.demand_with_sources(c.coord, c.state, c.activity, extra, weighted_sources);
            c.hold.apply(c.state, &mut demand, cfg, dt);
            if c.state != demand.state || c.activity != demand.activity {
                visit(Transition::new(i, c.coord, c.state, demand));
            }
        };
        if self.dirty {
            self.cells
                .sort_unstable_by_key(|c| (c.coord.z, c.coord.x, c.coord.y));
            self.resident = self
                .cells
                .iter()
                .enumerate()
                .filter_map(|(i, c)| (c.state != ChunkResidency::Unloaded).then_some(i))
                .collect();
            self.dirty = false;
        }
        let size = f64::from(cfg.chunk_size_m);
        let radius = |r: f32| (f64::from(r) / size).ceil() as i32;
        let r = radius(plan.search_radius());
        let sim_radius = radius(cfg.ranges().max_enter() + cfg.chunk_size_m);
        let width = (r.max(sim_radius) as usize)
            .saturating_mul(2)
            .saturating_add(1);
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
        let windows = [(view, r), (predicted, r), (sim, sim_radius)];
        let extra_windows = extra
            .iter()
            .map(|&origin| (chunk_coord(origin, cfg.chunk_size_m), sim_radius))
            .chain(weighted_sources.iter().map(|s| {
                let rad_m = if s.radius_override_m > 0.0 {
                    s.radius_override_m * 1.5 + cfg.ring_hysteresis_m + cfg.chunk_size_m
                } else {
                    plan.search_radius()
                        .max(cfg.ranges().max_enter() + cfg.chunk_size_m)
                };
                (chunk_coord(s.position, cfg.chunk_size_m), radius(rad_m))
            }));
        for (c, rad) in windows.into_iter().chain(extra_windows) {
            let left = c.x.saturating_sub(rad);
            let right = c.x.saturating_add(rad);
            for z in c.z.saturating_sub(rad)..=c.z.saturating_add(rad) {
                let start = self
                    .cells
                    .partition_point(|c| (c.coord.z, c.coord.x) < (z, left));
                let count =
                    self.cells[start..].partition_point(|c| (c.coord.z, c.coord.x) <= (z, right));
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
    pub activity: SystemActivity,
    pub priority: u16,
    pub distance: f64,
}
impl Transition {
    pub(super) fn new(index: usize, coord: IVec3, current: ChunkResidency, demand: Demand) -> Self {
        use ChunkResidency::*;
        let desired = demand.state;
        // Collision changes are urgent. Cover holes ahead of speculative detail
        // upgrades. Use the same ordering for I/O admission and publication.
        let base_priority: u16 = match (current, desired) {
            (_, ActiveSim) => u16::MAX,
            (ActiveSim, _) => 62_000,
            (Unloaded, LoadedDormant) if demand.gain > 0.5 => 57_000,
            (Unloaded, ProxyOnly) if demand.gain > 0.5 => 52_000,
            (_, LoadedDormant) => 48_000,
            (Unloaded, _) => 8_000,
            (_, ProxyOnly) => 4_000,
            (_, Unloaded) => 1_000,
        };
        let weight_bonus = if base_priority == u16::MAX || desired == Unloaded {
            0u16
        } else {
            (demand.source_weight.clamp(0.0, 1.0) * 2_000.0) as u16
        };
        let priority = base_priority.saturating_add(weight_bonus);
        Self {
            index,
            coord,
            current,
            desired,
            activity: demand.activity,
            priority,
            distance: demand.distance_sq
                * (1. - 0.65 * demand.gain)
                * (1.5 - 0.5 * demand.source_weight.clamp(0.0, 1.0)),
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
