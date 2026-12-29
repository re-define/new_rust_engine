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

    fn apply_warmup_gate(
        &mut self,
        id: u32,
        was: bool,
        was_merged: bool,
        desired_merged: bool,
    ) -> (bool, bool) {
        let n = &self.nodes[id as usize];
        let cfg = self.config;
        // 1. World Partition 3-state coordination: if an overlapping 128 m blueprint cell is still
        //    Unloaded or Loaded (not yet Activated), keep the HLOD aggregate visible to prevent holes.
        if !desired_merged
            && (was_merged || self.dt.is_none())
            && (self.has_unready_detail_cell)(n.min, n.max)
        {
            self.output.stats.warmup_held += 1;
            return (true, true);
        }
        if (self.residency_gate_enabled || self.has_cold_archive_pages)
            && was
            && desired_merged != self.history[id as usize].aggregate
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
                    self.output.stats.warmup_held += 1;
                    return (h.aggregate, true);
                }
                return (desired_merged, false);
            }
        }
        let h = &mut self.history[id as usize];
        h.warmup_remaining = 0;
        h.warmup_last_frame = 0;
        (desired_merged, false)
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
        if !visible && history.remaining > 0.0 {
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
        let history = &self.history[id as usize];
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
        let (merged, held_for_warmup) = self.apply_warmup_gate(id, was, was_merged, desired_merged);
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
mod tests;
