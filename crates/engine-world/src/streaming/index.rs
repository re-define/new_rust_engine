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

impl StreamPlan {
    /// The same conservative search windows bound both the immutable cell
    /// directory and the mutable, independently indexed sleeping actors.
    pub(crate) fn search_windows<'a>(
        &'a self,
        extra: &'a [DVec3],
        weighted_sources: &'a [StreamingSource],
    ) -> impl Iterator<Item = (IVec3, i32)> + 'a {
        let cfg = &self.cfg;
        let size = f64::from(cfg.chunk_size_m);
        let radius = move |rad_m: f32| (f64::from(rad_m) / size).ceil() as i32;

        let r = radius(self.search_radius());
        let windows = self.anchors().flat_map(move |sources| {
            let windows = [
                (cfg.chunk_coord(sources.view), r),
                (cfg.chunk_coord(sources.predicted), r),
                (cfg.chunk_coord(sources.authority), r),
            ];
            windows
                .into_iter()
                .enumerate()
                .filter_map(move |(i, entry)| (!windows[..i].contains(&entry)).then_some(entry))
        });
        let extra_windows = extra
            .iter()
            .map(move |&origin| (cfg.chunk_coord(origin), r))
            .chain(weighted_sources.iter().map(move |s| {
                let rad_m = if s.radius_override_m > 0.0 {
                    s.radius_override_m
                        + cfg.preload_margin_m
                        + cfg.ring_hysteresis_m
                        + cfg.chunk_size_m
                } else {
                    self.search_radius()
                };
                (cfg.chunk_coord(s.position), radius(rad_m))
            }));
        windows.chain(extra_windows)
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
        if let Some(i) = self.find_cell(coord) {
            self.cells[i].content_bounds = content_bounds;
        }
        if let Some([bmin, bmax]) = content_bounds {
            self.lh_grid.insert(coord, bmin, bmax);
        } else {
            self.lh_grid.remove(coord);
        }
    }

    fn find_cell(&self, coord: IVec3) -> Option<usize> {
        // Do not reorder an active transition list while registering new cells.
        if self.dirty {
            self.cells.iter().position(|c| c.coord == coord)
        } else {
            self.cells
                .binary_search_by_key(&(coord.z, coord.x, coord.y), |c| {
                    (c.coord.z, c.coord.x, c.coord.y)
                })
                .ok()
        }
    }

    pub fn reset(&mut self, coord: IVec3) {
        if !self.resident.is_empty()
            && let Some(i) = self.find_cell(coord)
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

    fn ensure_sorted(&mut self) {
        if !self.dirty {
            return;
        }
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

    fn collect_candidates(
        &mut self,
        plan: &StreamPlan,
        extra: &[DVec3],
        weighted_sources: &[StreamingSource],
    ) {
        let cfg = &plan.cfg;
        self.candidates.clear();
        self.candidates.extend(self.resident.iter().copied());
        for (c, rad) in plan.search_windows(extra, weighted_sources) {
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
            let distinct = plan.anchors().flat_map(|sources| {
                let anchors = [sources.view, sources.predicted, sources.authority];
                anchors
                    .into_iter()
                    .enumerate()
                    .filter_map(move |(i, pos)| (!anchors[..i].contains(&pos)).then_some(pos))
            });
            for anchor in distinct.chain(extra.iter().copied()) {
                collect_lh_candidates(
                    &self.lh_grid,
                    &self.cells,
                    &mut self.lh_hits,
                    &mut self.candidates,
                    anchor,
                    search_r,
                );
            }
            for s in weighted_sources {
                let r_m = if s.radius_override_m > 0.0 {
                    f64::from(s.radius_override_m + cfg.preload_margin_m + cfg.ring_hysteresis_m)
                } else {
                    search_r
                };
                collect_lh_candidates(
                    &self.lh_grid,
                    &self.cells,
                    &mut self.lh_hits,
                    &mut self.candidates,
                    s.position,
                    r_m,
                );
            }
        }
        self.candidates.sort_unstable();
        self.candidates.dedup();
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
        self.ensure_sorted();
        // Both the dense and indexed paths visit every resident. Fold this
        // signal into the visit so a stationary view needs no resident scan.
        self.retention_active = false;
        let r = (f64::from(plan.search_radius()) / f64::from(cfg.chunk_size_m)).ceil() as i32;
        // Extreme explicit radii should visit the directory once, not walk
        // billions of empty grid rows or overflow the integer search range.
        let largest = weighted_sources
            .iter()
            .filter(|s| s.radius_override_m > 0.)
            .map(|s| {
                ((s.radius_override_m
                    + cfg.preload_margin_m
                    + cfg.ring_hysteresis_m
                    + cfg.chunk_size_m)
                    / cfg.chunk_size_m)
                    .ceil() as usize
            })
            .fold(r as usize, usize::max);
        let width = largest.saturating_mul(2).saturating_add(1);
        let dense = self.cells.len() <= width.saturating_mul(width).saturating_mul(4).max(4096);
        if !dense {
            self.collect_candidates(plan, extra, weighted_sources);
        }
        let mut consider = |i: usize, c: &mut Cell, retention_active: &mut bool| {
            let mut demand = plan.demand_with_sources(
                c.coord,
                c.content_bounds,
                c.state,
                extra,
                weighted_sources,
            );
            *retention_active |= c.hold.apply(c.state, &mut demand, cfg, dt);
            if c.state != demand.state {
                visit(Transition::new(Some(i), c.coord, c.state, demand));
            }
        };
        if dense {
            for (i, cell) in self.cells.iter_mut().enumerate() {
                consider(i, cell, &mut self.retention_active);
            }
        } else {
            for &i in &self.candidates {
                consider(i, &mut self.cells[i], &mut self.retention_active);
            }
        }
    }
}

fn collect_lh_candidates(
    lh_grid: &LooseHierarchicalGrid<IVec3>,
    cells: &[Cell],
    hits: &mut Vec<IVec3>,
    candidates: &mut Vec<usize>,
    center: DVec3,
    radius: f64,
) {
    lh_grid.query_sphere(center, radius, hits);
    for &coord in hits.iter() {
        if let Ok(idx) = cells.binary_search_by_key(&(coord.z, coord.x, coord.y), |c| {
            (c.coord.z, c.coord.x, c.coord.y)
        }) {
            candidates.push(idx);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Transition {
    /// None selects the independent runtime population at this coordinate.
    pub index: Option<usize>,
    pub coord: IVec3,
    pub current: ChunkResidency,
    pub desired: ChunkResidency,
    pub priority: u16,
    pub sort_priority: f64,
    pub distance: f64,
}

impl Transition {
    pub(crate) fn new(
        index: Option<usize>,
        coord: IVec3,
        current: ChunkResidency,
        demand: Demand,
    ) -> Self {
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
        self.index.is_some()
            && self.current == ChunkResidency::Unloaded
            && self.desired >= ChunkResidency::Loaded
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
