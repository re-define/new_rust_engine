//! Spatial selection of render representations. Keys below refer to immutable
//! Render ECS pages. No entity, mesh handle, material or GPU object lives here.
use crate::streaming::StreamPlan;
use anyhow::{Result, ensure};
use glam::{DVec2, DVec3};
use std::ops::Range;

mod roots;
use roots::Roots;

fn default_warmup_frames() -> u8 {
    5
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepresentationConfig {
    /// Independent of the world cell grid. Level n doubles this extent n times.
    pub leaf_m: f32,
    pub levels: u8,
    pub aggregate_m: f32,
    pub hysteresis_m: f32,
    pub prewarm_m: f32,
    pub max_error_px: f32,
    /// Maximum consecutive frames to hold the previous HLOD cut while waiting for
    /// GPU residency confirmation on the target cut (UE 5.10 `HLODWarmupFrames = 5`).
    #[serde(default = "default_warmup_frames")]
    pub warmup_frames: u8,
}
impl RepresentationConfig {
    pub fn validate(self) -> Result<()> {
        ensure!(
            (1..=12).contains(&self.levels)
                && [self.leaf_m, self.aggregate_m, self.max_error_px]
                    .into_iter()
                    .all(|n| n.is_finite() && n > 0.)
                && self.hysteresis_m.is_finite()
                && self.hysteresis_m >= 0.
                && self.prewarm_m.is_finite()
                && self.prewarm_m >= self.hysteresis_m,
            "invalid representation grid, transition or warmup distance"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RepresentationNode {
    pub level: u8,
    pub min: DVec3,
    pub max: DVec3,
    /// Landmarks and large silhouettes use the extended horizon.
    pub horizon: bool,
    /// Conservative geometric error for the complete merged representation.
    pub error_m: f32,
    pub original: Range<u32>,
    pub aggregate: Range<u32>,
    pub children: Vec<u32>,
}

pub use engine_assets::RepresentationStats;

/// Per-page GPU prewarm demand using UE 5.10 screen-pixel & Virtual Texture sizing:
/// - `screen_pixels = (screen_size_px * 2.0).min(2048.0)` (drives NDAG / geometry prefetch)
/// - `vt_requested_pixels = (screen_pixels * 2.0).min(2048.0)` (drives SVT mip prefetch)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrewarmRequest {
    pub page_id: u32,
    pub screen_pixels: f32,
    pub vt_requested_pixels: f32,
}

#[derive(Default)]
struct History {
    frame: u64,
    active: bool,
    aggregate: bool,
    remaining: f32,
    /// UE 5.10 `FWorldPartitionHLODWarmupState`: frame of last consecutive warmup tick.
    warmup_last_frame: u64,
    /// Countdown remaining before forced cutover (initialized to `config.warmup_frames`).
    warmup_remaining: u8,
    /// Target direction (`true` = Detail->HLOD, `false` = HLOD->Detail) being warmed.
    warmup_target_aggregate: bool,
}

#[derive(Default)]
pub struct RepresentationSelection {
    pub visible: Vec<u32>,
    pub prewarm: Vec<u32>,
    /// UE 5.10 screen-pixel & VT mip prewarm hints matching `prewarm` pages.
    pub prewarm_requests: Vec<PrewarmRequest>,
    pub stats: RepresentationStats,
}

/// Nodes are built in post-order. A subtree contributes either its entire
/// merged range or its children, never both, including on a camera cut.
pub struct RepresentationIndex {
    config: RepresentationConfig,
    nodes: Vec<RepresentationNode>,
    roots: Roots,
    history: Vec<History>,
    resident_pages: Vec<bool>,
    /// Pages whose CPU static archive mesh is still cold on disk (orthogonal to GPU `resident_pages`
    /// so archive streaming never overwrites incremental GPU HLOD residency deltas!).
    cold_archive_pages: Vec<bool>,
    has_cold_archive_pages: bool,
    residency_gate_enabled: bool,
    residency_version: u64,
    has_active_retention: bool,
    frame: u64,
    pub(crate) selection: RepresentationSelection,
}
impl RepresentationIndex {
    pub fn nodes(&self) -> &[RepresentationNode] {
        &self.nodes
    }

    pub fn config(&self) -> RepresentationConfig {
        self.config
    }

    #[inline]
    pub fn residency_version(&self) -> u64 {
        self.residency_version
    }

    /// True when any HLOD node is actively waiting on GPU warmup or temporal retention (O(1)).
    #[inline]
    pub fn needs_tick(&self) -> bool {
        self.selection.stats.warmup_held > 0 || self.has_active_retention
    }

    /// Report the complete set of GPU-resident representation page indices for the current frame.
    /// Activates the HLOD warmup gate so switches wait up to `config.warmup_frames` frames for
    /// target pages to become resident before cutting over (camera cuts `dt == None` switch immediately).
    pub fn report_pages_resident(&mut self, resident_page_ids: &[u32]) {
        let mut changed = !self.residency_gate_enabled;
        self.residency_gate_enabled = true;
        let mut next = vec![false; self.resident_pages.len()];
        for &id in resident_page_ids {
            if let Some(slot) = next.get_mut(id as usize) {
                *slot = true;
            }
        }
        if next != self.resident_pages {
            self.resident_pages = next;
            changed = true;
        }
        if changed {
            self.residency_version = self.residency_version.wrapping_add(1);
        }
    }

    /// Report pages whose CPU static archive geometry is still cold on disk without touching
    /// GPU `resident_pages`. Cold archive pages hold the previous cut up to `warmup_frames`.
    pub fn report_cold_archive_pages(&mut self, cold_page_ids: &[u32]) {
        let mut next = vec![false; self.cold_archive_pages.len()];
        let mut any_cold = false;
        for &id in cold_page_ids {
            if let Some(slot) = next.get_mut(id as usize) {
                *slot = true;
                any_cold = true;
            }
        }
        if next != self.cold_archive_pages || any_cold != self.has_cold_archive_pages {
            self.cold_archive_pages = next;
            self.has_cold_archive_pages = any_cold;
            self.residency_version = self.residency_version.wrapping_add(1);
        }
    }

    /// Apply incremental `(entered, exited)` GPU-resident HLOD page ID deltas from the render thread.
    /// Avoids cloning/scanning 10k+ confirmed page IDs every frame and preserves quantized pose-hash
    /// early-out whenever no residency bit changed.
    pub fn apply_resident_page_deltas(&mut self, entered: &[u32], exited: &[u32]) {
        let mut changed = !self.residency_gate_enabled;
        self.residency_gate_enabled = true;
        for &id in entered {
            if let Some(slot) = self.resident_pages.get_mut(id as usize)
                && !*slot
            {
                *slot = true;
                changed = true;
            }
        }
        for &id in exited {
            if let Some(slot) = self.resident_pages.get_mut(id as usize)
                && *slot
            {
                *slot = false;
                changed = true;
            }
        }
        if changed {
            self.residency_version = self.residency_version.wrapping_add(1);
        }
    }

    pub fn new(
        config: RepresentationConfig,
        nodes: Vec<RepresentationNode>,
        pages: u32,
    ) -> Result<Self> {
        config.validate()?;
        let mut parented = vec![false; nodes.len()];
        let mut assigned = vec![false; pages as usize];
        for (i, n) in nodes.iter().enumerate() {
            ensure!(
                n.min.is_finite()
                    && n.max.is_finite()
                    && n.min.cmple(n.max).all()
                    && n.error_m.is_finite()
                    && n.error_m >= 0.
                    && n.level < config.levels,
                "invalid representation bounds or error"
            );
            ensure!(
                n.original.is_empty() != n.children.is_empty(),
                "expected original pages or children"
            );
            for range in [&n.original, &n.aggregate] {
                ensure!(
                    range.start <= range.end && range.end <= pages,
                    "invalid render page range"
                );
                for page in range.clone() {
                    ensure!(
                        !std::mem::replace(&mut assigned[page as usize], true),
                        "render page has multiple owners"
                    );
                }
            }
            for &child in &n.children {
                let c = child as usize;
                ensure!(
                    c < i
                        && nodes[c].level < n.level
                        && !parented[c]
                        && n.horizon == nodes[c].horizon
                        && n.min.cmple(nodes[c].min).all()
                        && n.max.cmpge(nodes[c].max).all(),
                    "invalid representation subtree"
                );
                parented[c] = true;
            }
        }
        ensure!(
            assigned.into_iter().all(|v| v),
            "unreachable representation pages"
        );
        let roots = parented
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| (!v).then_some(i as u32))
            .collect();
        let roots = Roots::new(roots, &nodes);
        let history = std::iter::repeat_with(History::default)
            .take(nodes.len())
            .collect();
        Ok(Self {
            config,
            nodes,
            roots,
            history,
            resident_pages: vec![false; pages as usize],
            cold_archive_pages: vec![false; pages as usize],
            has_cold_archive_pages: false,
            residency_gate_enabled: false,
            residency_version: 0,
            has_active_retention: false,
            frame: 0,
            selection: Default::default(),
        })
    }
    #[cfg(test)]
    pub(crate) fn resolve(&mut self, plan: &StreamPlan, dt: Option<f32>) {
        self.resolve_with_cells(plan, dt, |_, _| false);
    }

    /// Resolve the exclusive HLOD cut while coordinating with World Partition 3-state cell readiness.
    /// `has_unready_detail_cell(min, max)` returns `true` when any registered detail blueprint cell
    /// overlapping `[min, max]` is still `Unloaded` or `Loaded` (not yet `Activated`); in that case,
    /// an existing HLOD aggregate is held visible so the horizon never tears or develops holes.
    pub(crate) fn resolve_with_cells<F>(
        &mut self,
        plan: &StreamPlan,
        dt: Option<f32>,
        has_unready_detail_cell: F,
    ) where
        F: Fn(DVec3, DVec3) -> bool,
    {
        self.frame += 1;
        self.selection.visible.clear();
        self.selection.prewarm.clear();
        self.selection.prewarm_requests.clear();
        self.selection.stats = RepresentationStats::default();
        let mut visitor = Visitor {
            config: self.config,
            nodes: &self.nodes,
            history: &mut self.history,
            resident_pages: &self.resident_pages,
            cold_archive_pages: &self.cold_archive_pages,
            has_cold_archive_pages: self.has_cold_archive_pages,
            residency_gate_enabled: self.residency_gate_enabled,
            output: &mut self.selection,
            frame: self.frame,
            plan,
            projection: plan.focal_px() / f64::from(self.config.max_error_px),
            dt,
            has_active_retention: false,
            has_unready_detail_cell,
        };
        self.roots.visit(&mut visitor);
        self.has_active_retention = visitor.has_active_retention;
        self.selection.stats.prewarm = self.selection.prewarm.len() as u32;
    }
}

struct Visitor<'a, F> {
    config: RepresentationConfig,
    nodes: &'a [RepresentationNode],
    history: &'a mut [History],
    resident_pages: &'a [bool],
    cold_archive_pages: &'a [bool],
    has_cold_archive_pages: bool,
    residency_gate_enabled: bool,
    output: &'a mut RepresentationSelection,
    frame: u64,
    plan: &'a StreamPlan,
    projection: f64,
    dt: Option<f32>,
    has_active_retention: bool,
    has_unready_detail_cell: F,
}
impl<F: Fn(DVec3, DVec3) -> bool> Visitor<'_, F> {
    fn prewarm_sizing(&self, n: &RepresentationNode) -> (f32, f32) {
        let eye = self.plan.eye();
        let dist = eye.distance(eye.clamp(n.min, n.max)).max(1.0);
        let radius = (n.max - n.min).length() * 0.5;
        let screen_size =
            ((2.0 * radius.max(1.0) / dist) * self.plan.focal_px()).clamp(1.0, 2048.0) as f32;
        // UE 5.10 HLOD warmup formula: ScreenPixels = ScreenSize * 2.0, VTRequestedPixels = min(ScreenPixels * 2.0, 2048).
        let screen_pixels = (screen_size * 2.0).min(2048.0);
        let vt_requested_pixels = (screen_pixels * 2.0).min(2048.0);
        (screen_pixels, vt_requested_pixels)
    }

    fn push_prewarm_range(&mut self, n: &RepresentationNode, range: &Range<u32>) {
        if range.is_empty() {
            return;
        }
        let (screen_pixels, vt_requested_pixels) = self.prewarm_sizing(n);
        for page_id in range.clone() {
            self.output.prewarm.push(page_id);
            self.output.prewarm_requests.push(PrewarmRequest {
                page_id,
                screen_pixels,
                vt_requested_pixels,
            });
        }
    }

    fn range_resident(&self, range: &Range<u32>) -> bool {
        range.clone().all(|p| {
            let idx = p as usize;
            let cpu_ok = !self.cold_archive_pages.get(idx).copied().unwrap_or(false);
            let gpu_ok = !self.residency_gate_enabled
                || self.resident_pages.get(idx).copied().unwrap_or(false);
            cpu_ok && gpu_ok
        })
    }
    fn target_cut_resident(&self, n: &RepresentationNode, want_merged: bool) -> bool {
        if want_merged {
            return self.range_resident(&n.aggregate);
        }
        if !self.range_resident(&n.original) {
            return false;
        }
        for &child in &n.children {
            let c = &self.nodes[child as usize];
            if !c.aggregate.is_empty() {
                let (dist, cutoff) = self.distance_and_cutoff(c);
                if dist >= cutoff + f64::from(self.config.hysteresis_m) {
                    if !self.range_resident(&c.aggregate) {
                        return false;
                    }
                    continue;
                }
            }
            if !self.target_cut_resident(c, false) {
                return false;
            }
        }
        true
    }
    fn enqueue_target_prewarm(&mut self, n: &RepresentationNode, want_merged: bool) {
        if want_merged {
            self.push_prewarm_range(n, &n.aggregate);
        } else {
            self.push_prewarm_range(n, &n.original);
            for &child in &n.children {
                self.warm(child);
            }
        }
    }
    fn reach(&self, n: &RepresentationNode, was: bool) -> f64 {
        let xz = |p: DVec3| DVec2::new(p.x, p.z);
        self.plan.representation_reach(
            xz((n.min + n.max) * 0.5),
            xz((n.max - n.min) * 0.5),
            n.horizon,
            was,
        )
    }
    fn distance_and_cutoff(&self, n: &RepresentationNode) -> (f64, f64) {
        let eye = self.plan.eye();
        let dist = eye.distance(eye.clamp(n.min, n.max));
        let cfg = self.config;
        let cutoff = (f64::from(cfg.aggregate_m) * f64::from(1u32 << n.level))
            .max(f64::from(n.error_m) * self.projection);
        (dist, cutoff)
    }
    // Only warm the part of the next cut within the guard band. A sparse
    // parent can be much wider than that band, especially above a valley.
    fn warm(&mut self, id: u32) {
        let n = &self.nodes[id as usize];
        if self.reach(n, false) < -f64::from(self.config.prewarm_m) {
            return;
        }
        self.warm_inside(n);
    }
    fn warm_inside(&mut self, n: &RepresentationNode) {
        if !n.aggregate.is_empty() {
            let (dist, cutoff) = self.distance_and_cutoff(n);
            if dist >= cutoff + f64::from(self.config.hysteresis_m) {
                self.push_prewarm_range(n, &n.aggregate);
                return;
            }
        }
        if !n.original.is_empty() {
            self.push_prewarm_range(n, &n.original);
        } else {
            for &child in &n.children {
                self.warm(child);
            }
        }
    }
    fn visit(&mut self, id: u32) {
        self.descend(id, 0.);
    }

    fn descend(&mut self, id: u32, inherited: f32) {
        self.output.stats.visited += 1;
        let n = &self.nodes[id as usize];
        let history = &self.history[id as usize];
        let was = history.active && self.dt.is_some() && history.frame + 1 == self.frame;
        let cfg = self.config;
        let reach = self.reach(n, was);
        let history = &mut self.history[id as usize];
        history.frame = self.frame;
        let visible = reach >= 0.;
        history.remaining = if visible {
            self.plan.retention()
        } else if was {
            (history.remaining - self.dt.unwrap_or(0.)).max(inherited)
        } else {
            inherited
        };
        history.active = visible || history.remaining > 0.;
        if history.active && history.remaining > 0.0 {
            self.has_active_retention = true;
        }
        if !history.active {
            if reach >= -f64::from(cfg.prewarm_m) {
                // A released node no longer gets the outgoing band's padding.
                if was {
                    self.warm(id);
                } else {
                    self.warm_inside(n);
                }
            }
            return;
        }
        if n.aggregate.is_empty() {
            self.original(n, inherited);
            return;
        }
        let (dist, cutoff) = self.distance_and_cutoff(n);
        let history = &mut self.history[id as usize];
        let threshold = if was && history.aggregate {
            cutoff
        } else {
            cutoff + f64::from(cfg.hysteresis_m)
        };
        // Retention can outlast the predicting source or a camera turn.
        // Don't order a new coarse mesh on exit, but still enforce the
        // current lens' screen-error limit for every retained page.
        let was_merged = was && history.aggregate;
        let desired_merged = if visible {
            dist >= threshold
        } else {
            was_merged && dist >= f64::from(n.error_m) * self.projection
        };
        let mut merged = desired_merged;
        let mut held_for_warmup = false;
        // 1. World Partition 3-state coordination: if an overlapping 128 m blueprint cell is still
        //    Unloaded or Loaded (not yet Activated), keep the HLOD aggregate visible to prevent holes.
        if !desired_merged
            && (was_merged || self.dt.is_none())
            && (self.has_unready_detail_cell)(n.min, n.max)
        {
            merged = true;
            held_for_warmup = true;
            self.output.stats.warmup_held += 1;
        } else if (self.residency_gate_enabled || self.has_cold_archive_pages)
            && was
            && desired_merged != history.aggregate
            && cfg.warmup_frames > 0
        {
            // 2. UE 5.10 bidirectional 5-frame GPU warmup gate (`FWorldPartitionHLODWarmupState`)
            //    with interruption auto-reset (`warmup_last_frame + 1 < frame`).
            if !self.target_cut_resident(n, desired_merged) {
                let h = &mut self.history[id as usize];
                let interrupted = h.warmup_last_frame + 1 < self.frame
                    || h.warmup_target_aggregate != desired_merged;
                if interrupted {
                    h.warmup_remaining = cfg.warmup_frames;
                    h.warmup_target_aggregate = desired_merged;
                }
                h.warmup_last_frame = self.frame;
                if h.warmup_remaining > 0 {
                    h.warmup_remaining -= 1;
                    if h.warmup_remaining > 0 {
                        self.has_active_retention = true;
                    }
                    merged = h.aggregate;
                    held_for_warmup = true;
                    self.output.stats.warmup_held += 1;
                }
            } else {
                let h = &mut self.history[id as usize];
                h.warmup_remaining = 0;
                h.warmup_last_frame = 0;
            }
        } else {
            let h = &mut self.history[id as usize];
            h.warmup_remaining = 0;
            h.warmup_last_frame = 0;
        }
        let history = &mut self.history[id as usize];
        if was && merged != history.aggregate {
            self.output.stats.switches += 1;
        }
        history.aggregate = merged;
        let history_remaining = history.remaining;
        if held_for_warmup {
            self.enqueue_target_prewarm(n, desired_merged);
        }
        // An original child retained after a parent split may enter the
        // guard band from outside. Keep requesting its next cut in that band,
        // just as we would for an inactive node approaching the same edge.
        let guard = f64::from(cfg.prewarm_m);
        let warm = reach >= -guard;
        if merged {
            self.output.visible.extend(n.aggregate.clone());
            self.output.stats.aggregates += n.aggregate.len() as u32;
            if warm && dist < cutoff + guard {
                self.push_prewarm_range(n, &n.original);
                for &child in &n.children {
                    self.warm(child);
                }
            }
        } else {
            if warm && dist + guard >= cutoff {
                self.push_prewarm_range(n, &n.aggregate);
            }
            // A merged parent also drew children beyond the current sector.
            // Give its full replacement the unexpired coverage once, so it
            // can crossfade together without refreshing its lease each tick.
            let remaining = if was_merged {
                history_remaining
            } else {
                inherited
            };
            self.original(n, remaining);
        }
    }

    fn original(&mut self, n: &RepresentationNode, inherited: f32) {
        if !n.original.is_empty() {
            self.output.stats.originals += n.original.len() as u32;
            self.output.stats.visible_leaves += 1;
            self.output.visible.extend(n.original.clone());
        }
        for &child in &n.children {
            self.descend(child, inherited);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StreamSources, StreamView, StreamingConfig};
    fn config() -> RepresentationConfig {
        RepresentationConfig {
            leaf_m: 35.,
            levels: 3,
            aggregate_m: 40.,
            hysteresis_m: 8.,
            prewarm_m: 20.,
            max_error_px: 2.,
            warmup_frames: 5,
        }
    }
    fn leaf(i: u32) -> RepresentationNode {
        RepresentationNode {
            min: DVec3::ZERO,
            max: DVec3::Y,
            level: 0,
            horizon: true,
            error_m: 0.,
            original: i..i + 1,
            aggregate: i + 1..i + 2,
            children: Vec::new(),
        }
    }
    fn select(index: &mut RepresentationIndex, x: f64, height: u32) -> &RepresentationSelection {
        let view = StreamView::new(-DVec3::X, std::f32::consts::FRAC_PI_2, 1.).with_height(height);
        let cfg = StreamingConfig {
            hlod_horizon_m: 400.,
            ..Default::default()
        };
        index.resolve(
            &cfg.plan(StreamSources::camera(DVec3::X * x), view),
            Some(0.016),
        );
        &index.selection
    }

    #[test]
    fn exclusive_cut_warms_next_level_and_holds_the_previous_side_in_the_band() -> Result<()> {
        let mut parent = leaf(4);
        parent.original = 0..0;
        parent.aggregate = 4..5;
        parent.level = 1;
        parent.children = vec![0, 1];
        let mut index = RepresentationIndex::new(config(), vec![leaf(0), leaf(2), parent], 5)?;
        let near = select(&mut index, 37., 720);
        assert_eq!(near.visible, [0, 2]);
        assert_eq!(near.prewarm, [1, 3]);
        assert_eq!(select(&mut index, 46., 720).visible, [0, 2]);
        assert_eq!(select(&mut index, 49., 720).visible, [1, 3]);
        assert_eq!(select(&mut index, 41., 720).visible, [1, 3]);
        let mid = select(&mut index, 74., 720);
        assert_eq!(mid.visible, [1, 3]);
        assert_eq!(mid.prewarm, [4]);
        let far = select(&mut index, 90., 720);
        assert_eq!(far.visible, [4]);
        assert_eq!(far.prewarm, [1, 3]);
        assert_eq!(far.stats.switches, 1);
        assert_eq!(select(&mut index, 84., 720).visible, [4]);
        assert_eq!(select(&mut index, 39., 720).visible, [0, 2]);
        let outside = select(&mut index, 500., 720);
        assert!(outside.visible.is_empty() && outside.prewarm.is_empty());
        Ok(())
    }
    #[test]
    fn sparse_forest_visits_local_roots_and_retires_previous_view_after_a_turn() -> Result<()> {
        let count = 65_536;
        let nodes = (0..count)
            .map(|i| {
                let mut l = leaf(i * 2);
                l.min.x = (f64::from(i) - 32_768.) * 100.;
                l.max.x = l.min.x;
                l
            })
            .collect();
        let mut index = RepresentationIndex::new(config(), nodes, count * 2)?;
        let cfg = StreamingConfig {
            loading_range_m: 32.,
            preload_margin_m: 16.,
            hlod_horizon_m: 82.,
            ring_hysteresis_m: 2.,
            view_coverage: Some(crate::ViewCoverage {
                detail_ahead_m: 0.,
                hlod_ahead_m: 0.,
                prediction_limit_m: 50.,
                retention_s: 0.4,
            }),
            ..Default::default()
        };
        let start = cfg.plan(StreamSources::camera(DVec3::ZERO), StreamView::default());
        index.resolve(&start, None);
        assert_eq!(index.selection.visible, [count]);
        assert_eq!(index.selection.prewarm, [count - 1, count + 3]);
        assert!(index.selection.stats.visited <= 32);
        let far = cfg.plan(
            StreamSources {
                predicted: DVec3::X * 50_030.,
                ..StreamSources::camera(DVec3::X * 50_000.)
            },
            StreamView::default(),
        );
        index.resolve(&far, Some(0.1));
        assert_eq!(index.selection.visible, [count, count + 1000, count + 1003]);
        assert!(index.selection.stats.visited <= 64);
        index.resolve(&far, Some(0.32));
        assert_eq!(index.selection.visible, [count + 1000, count + 1003]);
        index.resolve(&start, None);
        assert_eq!(index.selection.visible, [count]);
        assert!(index.selection.stats.visited <= 32);
        Ok(())
    }

    #[test]
    fn a_split_prewarm_band_includes_the_retained_outer_child() -> Result<()> {
        let mut outer = leaf(2);
        outer.min.x = -70.;
        outer.max.x = -70.;
        let mut parent = leaf(4);
        parent.min.x = -70.;
        parent.level = 1;
        parent.original = 0..0;
        parent.aggregate = 4..5;
        parent.children = vec![0, 1];
        let mut index = RepresentationIndex::new(config(), vec![leaf(0), outer, parent], 5)?;
        let cfg = StreamingConfig {
            loading_range_m: 32.,
            preload_margin_m: 16.,
            hlod_horizon_m: 120.,
            ring_hysteresis_m: 2.,
            view_coverage: Some(crate::ViewCoverage {
                detail_ahead_m: 0.,
                hlod_ahead_m: 0.,
                prediction_limit_m: 50.,
                retention_s: 0.5,
            }),
            ..Default::default()
        };
        let plan = |x| cfg.plan(StreamSources::camera(DVec3::X * x), StreamView::default());
        index.resolve(&plan(110.), None);
        assert_eq!(index.selection.visible, [4]);
        // The parent splits at 80 m. Its second child is still 140 m away,
        // outside demand but just inside the 20 m prewarm band.
        index.resolve(&plan(70.), Some(0.016));
        assert_eq!(index.selection.visible, [1, 2]);
        assert_eq!(index.selection.prewarm, [4, 3]);
        index.resolve(&plan(50.), Some(0.016));
        assert_eq!(index.selection.visible, [1, 3]);
        Ok(())
    }

    #[test]
    fn a_retiring_subtree_obeys_the_new_lens_without_dropping_its_leaves() -> Result<()> {
        let mut parent = leaf(4);
        parent.level = 1;
        parent.error_m = 0.25;
        parent.original = 0..0;
        parent.aggregate = 4..5;
        parent.children = vec![0, 1];
        let mut index = RepresentationIndex::new(config(), vec![leaf(0), leaf(2), parent], 5)?;
        let cfg = StreamingConfig {
            loading_range_m: 32.,
            preload_margin_m: 16.,
            hlod_horizon_m: 82.,
            ring_hysteresis_m: 2.,
            view_coverage: Some(crate::ViewCoverage {
                detail_ahead_m: 0.,
                hlod_ahead_m: 120.,
                prediction_limit_m: 50.,
                retention_s: 0.5,
            }),
            ..Default::default()
        };
        let plan = |dir, height| {
            cfg.plan(
                StreamSources::camera(DVec3::X * 110.),
                StreamView::new(dir, std::f32::consts::FRAC_PI_2, 1.).with_height(height),
            )
        };
        index.resolve(&plan(-DVec3::X, 720), None);
        assert_eq!(index.selection.visible, [4]);
        index.resolve(&plan(DVec3::X, 720), Some(0.125));
        assert_eq!(index.selection.visible, [4]);
        // At 2160p the same parent would project 2.45 pixels (>2).
        index.resolve(&plan(DVec3::X, 2160), Some(0.125));
        assert_eq!(index.selection.visible, [0, 2]);
        assert_eq!(index.selection.stats.switches, 1);
        for remaining in [true, false] {
            index.resolve(&plan(DVec3::X, 720), Some(0.125));
            assert_eq!(index.selection.visible.len(), if remaining { 2 } else { 0 });
        }
        Ok(())
    }

    #[test]
    fn screen_error_can_override_distance_and_an_invalid_tree_cannot_publish() -> Result<()> {
        let mut l = leaf(0);
        l.error_m = 0.25;
        let mut index = RepresentationIndex::new(config(), vec![l.clone()], 2)?;
        assert_eq!(select(&mut index, 96., 720).visible, [1]);
        assert_eq!(select(&mut index, 96., 2160).visible, [0]);
        assert!(RepresentationIndex::new(config(), vec![l.clone(), l.clone()], 2).is_err());
        l.children = vec![0];
        l.original = 0..0;
        assert!(RepresentationIndex::new(config(), vec![l], 2).is_err());
        Ok(())
    }

    #[test]
    fn residency_warmup_gate_holds_previous_cut_until_gpu_ready_or_warmup_expires() -> Result<()> {
        let mut cfg = config();
        cfg.warmup_frames = 3;
        let mut index = RepresentationIndex::new(cfg, vec![leaf(0)], 2)?;

        // Initial cut at near distance (page 0 visible); report page 0 resident, page 1 NOT yet resident.
        index.report_pages_resident(&[0]);
        let near_cfg = StreamingConfig {
            hlod_horizon_m: 400.,
            ..Default::default()
        };
        let view = StreamView::new(-DVec3::X, std::f32::consts::FRAC_PI_2, 1.).with_height(720);
        let plan = |x| near_cfg.plan(StreamSources::camera(DVec3::X * x), view);

        // Camera cut (dt = None) initializes immediately to original page 0.
        index.resolve(&plan(30.), None);
        assert_eq!(index.selection.visible, [0]);

        // Move past aggregate threshold (49 m): target page 1 is not resident -> held for warmup!
        index.resolve(&plan(49.), Some(0.016));
        assert_eq!(index.selection.visible, [0]);
        assert!(index.selection.prewarm.contains(&1));
        assert_eq!(index.selection.stats.warmup_held, 1);

        // Frame 2 still not resident -> still held on previous cut [0].
        index.resolve(&plan(49.), Some(0.016));
        assert_eq!(index.selection.visible, [0]);
        assert_eq!(index.selection.stats.warmup_held, 1);

        // GPU confirms page 1 resident -> switches cleanly on the very next frame!
        index.report_pages_resident(&[0, 1]);
        index.resolve(&plan(49.), Some(0.016));
        assert_eq!(index.selection.visible, [1]);
        assert_eq!(index.selection.stats.warmup_held, 0);
        assert_eq!(index.selection.stats.switches, 1);

        // Now move back close while page 0 is evicted: holds for exactly warmup_frames (3), then cuts over to prevent deadlock.
        index.report_pages_resident(&[1]);
        for _ in 0..3 {
            index.resolve(&plan(30.), Some(0.016));
            assert_eq!(index.selection.visible, [1]);
            assert_eq!(index.selection.stats.warmup_held, 1);
        }
        // 4th frame exceeds warmup_frames = 3 -> switches cleanly!
        index.resolve(&plan(30.), Some(0.016));
        assert_eq!(index.selection.visible, [0]);
        assert_eq!(index.selection.stats.switches, 1);

        // Camera cut (dt = None) ALWAYS bypasses warmup gate immediately.
        index.report_pages_resident(&[]);
        index.resolve(&plan(60.), None);
        assert_eq!(index.selection.visible, [1]);

        // Interruption auto-reset: interrupt warmup midway and verify the 3-frame countdown restarts,
        // and verify UE 5.10 screen-pixel & VT prewarm request sizing is emitted.
        index.report_pages_resident(&[1]);
        index.resolve(&plan(30.), Some(0.016)); // held #1
        assert_eq!(index.selection.visible, [1]);
        assert!(
            index
                .selection
                .prewarm_requests
                .iter()
                .any(|r| r.page_id == 0
                    && r.screen_pixels > 0.0
                    && r.vt_requested_pixels >= r.screen_pixels)
        );
        // Camera retreats back past threshold -> interrupts Detail warmup!
        index.resolve(&plan(60.), Some(0.016));
        assert_eq!(index.selection.visible, [1]);
        // Approaching again must get a full fresh 3-frame warmup countdown!
        for _ in 0..3 {
            index.resolve(&plan(30.), Some(0.016));
            assert_eq!(index.selection.visible, [1]);
        }
        index.resolve(&plan(30.), Some(0.016));
        assert_eq!(index.selection.visible, [0]);

        // World Partition 3-state coordination: if an overlapping detail cell is unready (Loaded/Unloaded),
        // HLOD stays visible even when camera approaches!
        index.report_pages_resident(&[0, 1]);
        index.resolve(&plan(60.), None);
        assert_eq!(index.selection.visible, [1]);
        index.resolve_with_cells(&plan(30.), Some(0.016), |_, _| true);
        assert_eq!(index.selection.visible, [1]);
        assert_eq!(index.selection.stats.warmup_held, 1);
        index.resolve_with_cells(&plan(30.), Some(0.016), |_, _| false);
        assert_eq!(index.selection.visible, [0]);
        Ok(())
    }
}
