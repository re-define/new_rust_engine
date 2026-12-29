use super::{view::Retention, *};
use crate::lh_grid::{LhGridConfig, LooseHierarchicalGrid};

struct Cell {
    coord: IVec3,
    state: ChunkResidency,
    hold: Retention,
    content_bounds: Option<[DVec3; 2]>,
}

/// UE `URuntimePartitionLHGrid` + sorted 128 m cell table:
/// - Level-0 uniform 128 m cells use sorted Z/X binary search (cache-friendly at 65k+ cells).
/// - Oversized cells with custom `content_bounds` automatically promote into `LooseHierarchicalGrid`
///   with UE's 1/4-cell loose overhang tolerance so wide landmarks stream in cleanly.
pub(crate) struct StreamIndex {
    cells: Vec<Cell>,
    dirty: bool,
    resident: std::collections::BTreeSet<usize>,
    retention_active: bool,
    candidates: Vec<usize>,
    lh_grid: LooseHierarchicalGrid<IVec3>,
    lh_hits: Vec<IVec3>,
}

impl Default for StreamIndex {
    fn default() -> Self {
        Self {
            cells: Vec::new(),
            dirty: false,
            resident: std::collections::BTreeSet::new(),
            retention_active: false,
            candidates: Vec::new(),
            lh_grid: LooseHierarchicalGrid::new(LhGridConfig::default()),
            lh_hits: Vec::new(),
        }
    }
}

impl StreamIndex {
    pub fn configure_cell_grid(&mut self, chunk_size_m: f32, chunk_height_m: Option<f32>) {
        let want_3d = chunk_height_m.is_some();
        if (self.lh_grid.config().base_cell_size_m - f64::from(chunk_size_m)).abs() > 1e-3
            || self.lh_grid.config().enable_vertical != want_3d
        {
            let mut cfg = self.lh_grid.config();
            cfg.base_cell_size_m = f64::from(chunk_size_m).max(1.0);
            cfg.enable_vertical = want_3d;
            let mut next = LooseHierarchicalGrid::new(cfg);
            for c in &self.cells {
                if let Some([bmin, bmax]) = c.content_bounds {
                    next.insert(c.coord, bmin, bmax);
                }
            }
            self.lh_grid = next;
        }
    }

    pub fn add(&mut self, coord: IVec3, content_bounds: Option<[DVec3; 2]>) {
        if let Some([bmin, bmax]) = content_bounds {
            self.lh_grid.insert(coord, bmin, bmax);
        }
        self.cells.push(Cell {
            coord,
            state: ChunkResidency::Unloaded,
            hold: Default::default(),
            content_bounds,
        });
        self.dirty = true;
    }

    pub fn update_bounds(&mut self, coord: IVec3, content_bounds: Option<[DVec3; 2]>) {
        if let Some(cell) = self.cells.iter_mut().find(|c| c.coord == coord) {
            cell.content_bounds = content_bounds;
        }
        if let Some([bmin, bmax]) = content_bounds {
            self.lh_grid.insert(coord, bmin, bmax);
        } else {
            self.lh_grid.remove(coord);
        }
    }

    pub fn reset(&mut self, coord: IVec3) {
        if let Some(i) = self
            .resident
            .iter()
            .copied()
            .find(|&i| self.cells[i].coord == coord)
        {
            self.set(i, ChunkResidency::Unloaded);
        }
    }

    pub fn state(&self, i: usize) -> ChunkResidency {
        self.cells[i].state
    }

    pub fn set(&mut self, i: usize, state: ChunkResidency) {
        self.cells[i].state = state;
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

    pub fn has_active_retention(&self) -> bool {
        self.retention_active
    }

    /// Query the same Z/X/Y table that drives residency. The HLOD resolver runs
    /// after visit and all committed transitions, so no second per-frame index is needed.
    pub fn has_unready(&self, lo: IVec3, hi: IVec3) -> bool {
        debug_assert!(!self.dirty);
        let relevant = |c: &Cell| {
            c.state != ChunkResidency::Activated
                && c.coord.cmpge(lo).all()
                && c.coord.cmple(hi).all()
        };
        let start = |z| {
            self.cells
                .partition_point(|c| (c.coord.z, c.coord.x) < (z, lo.x))
        };
        if hi.z.saturating_sub(lo.z) < 8 {
            return (lo.z..=hi.z).any(|z| {
                self.cells[start(z)..]
                    .iter()
                    .take_while(|c| c.coord.z == z && c.coord.x <= hi.x)
                    .any(relevant)
            });
        }
        self.cells[start(lo.z)..]
            .iter()
            .take_while(|c| c.coord.z <= hi.z)
            .any(relevant)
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
        // Both the dense and indexed paths visit every resident. Fold this
        // signal into the visit so a stationary view needs no resident scan.
        self.retention_active = false;
        let mut consider = |i, c: &mut Cell| {
            let mut demand = plan.demand_with_sources(
                c.coord,
                c.content_bounds,
                c.state,
                extra,
                weighted_sources,
            );
            self.retention_active |= c.hold.apply(c.state, &mut demand, cfg, dt);
            if c.state != demand.state {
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
        let width = (r as usize).saturating_mul(2).saturating_add(1);
        // Dense traversal is faster on small maps and caps pathological radii.
        if self.cells.len() <= width.saturating_mul(width).saturating_mul(4).max(4096) {
            for (i, cell) in self.cells.iter_mut().enumerate() {
                consider(i, cell);
            }
            return;
        }
        self.candidates.clear();
        self.candidates.extend(self.resident.iter().copied());
        let view = cfg.chunk_coord(sources.view);
        let predicted = cfg.chunk_coord(sources.predicted);
        let auth = cfg.chunk_coord(sources.authority);
        let windows = [(view, r), (predicted, r), (auth, r)];
        let extra_windows = extra
            .iter()
            .map(|&origin| (cfg.chunk_coord(origin), r))
            .chain(weighted_sources.iter().map(|s| {
                let rad_m = if s.radius_override_m > 0.0 {
                    s.radius_override_m
                        + cfg.preload_margin_m
                        + cfg.ring_hysteresis_m
                        + cfg.chunk_size_m
                } else {
                    plan.search_radius()
                };
                (cfg.chunk_coord(s.position), radius(rad_m))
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
        if !self.lh_grid.is_empty() {
            let search_r = f64::from(plan.search_radius());
            let anchors = [sources.view, sources.predicted, sources.authority];
            for anchor in anchors.into_iter().chain(extra.iter().copied()) {
                self.lh_grid
                    .query_sphere(anchor, search_r, &mut self.lh_hits);
                for &coord in &self.lh_hits {
                    if let Ok(idx) = self
                        .cells
                        .binary_search_by_key(&(coord.z, coord.x, coord.y), |c| {
                            (c.coord.z, c.coord.x, c.coord.y)
                        })
                    {
                        self.candidates.push(idx);
                    }
                }
            }
            for s in weighted_sources {
                let r_m = if s.radius_override_m > 0.0 {
                    f64::from(s.radius_override_m + cfg.preload_margin_m + cfg.ring_hysteresis_m)
                } else {
                    search_r
                };
                self.lh_grid
                    .query_sphere(s.position, r_m, &mut self.lh_hits);
                for &coord in &self.lh_hits {
                    if let Ok(idx) = self
                        .cells
                        .binary_search_by_key(&(coord.z, coord.x, coord.y), |c| {
                            (c.coord.z, c.coord.x, c.coord.y)
                        })
                    {
                        self.candidates.push(idx);
                    }
                }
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
    pub sort_priority: f64,
    pub distance: f64,
}

impl Transition {
    pub(super) fn new(index: usize, coord: IVec3, current: ChunkResidency, demand: Demand) -> Self {
        use ChunkResidency::*;
        let desired = demand.state;
        // Activation takes highest priority; zero-I/O Loaded<->Activated toggles beat cold loads;
        // forward-sector Loaded preloads beat behind-camera preloads; unloads run last unless under memory pressure.
        let base_priority: u16 = match (current, desired) {
            (Loaded, Activated) => u16::MAX,
            (Unloaded, Activated) => 63_000,
            (Activated, Loaded) => 56_000,
            (Unloaded, Loaded) if demand.gain > 0.5 => 50_000,
            (Unloaded, Loaded) => 42_000,
            (_, Unloaded) => 1_000,
            _ => 0,
        };
        let weight_bonus = if base_priority >= 63_000 || desired == Unloaded {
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
            priority,
            sort_priority: demand.sort_priority,
            distance: demand.distance_sq
                * (1. - 0.65 * demand.gain)
                * (1.5 - 0.5 * demand.source_weight.clamp(0.0, 1.0)),
        }
    }

    /// Warm transition between `Loaded` and `Activated` (no disk I/O or entity respawn).
    #[inline]
    pub fn toggle(self) -> bool {
        self.current >= ChunkResidency::Loaded && self.desired >= ChunkResidency::Loaded
    }

    /// Cold load from `Unloaded` into `Loaded` or `Activated`.
    #[inline]
    pub fn cold(self) -> bool {
        self.current == ChunkResidency::Unloaded && self.desired >= ChunkResidency::Loaded
    }

    pub fn needs_rows(self, source: &ChunkSource) -> bool {
        if !self.cold() {
            return false;
        }
        if let ChunkSource::Memory { blueprint: bp, .. } = source {
            return !bp.detail_entities.is_empty()
                || !bp.shared_entities.is_empty()
                || bp.fast_geo.is_some();
        }
        true
    }
}
