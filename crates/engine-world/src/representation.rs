//! Spatial selection of render representations. Keys below refer to immutable
//! Render ECS pages. No entity, mesh handle, material or GPU object lives here.
use crate::streaming::StreamPlan;
use anyhow::{Result, ensure};
use glam::DVec3;
use std::ops::Range;

mod roots;
mod visitor;
use roots::Roots;
use visitor::Visitor;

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
    cold_archive_count: usize,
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

    /// A retune keeps the page directory. The render thread only sends deltas.
    pub(crate) fn adopt_gpu_feedback(&mut self, previous: &mut Self) {
        if previous.residency_gate_enabled && self.page_count() == previous.page_count() {
            self.resident_pages = std::mem::take(&mut previous.resident_pages);
            self.residency_gate_enabled = true;
            self.residency_version = previous.residency_version.wrapping_add(1);
        }
    }

    pub(crate) fn page_count(&self) -> usize {
        self.cold_archive_pages.len()
    }

    pub(crate) fn selection_version(&self) -> u64 {
        self.frame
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

    /// Apply verified local page deltas independently of GPU residency.
    pub(crate) fn apply_archive_deltas(&mut self, changes: impl IntoIterator<Item = (u32, bool)>) {
        let mut changed = false;
        for (id, cold) in changes {
            let slot = &mut self.cold_archive_pages[id as usize];
            if *slot != cold {
                *slot = cold;
                if cold {
                    self.cold_archive_count += 1;
                } else {
                    self.cold_archive_count -= 1;
                }
                changed = true;
            }
        }
        if changed {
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
            cold_archive_count: 0,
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
            has_cold_archive_pages: self.cold_archive_count != 0,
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

#[cfg(test)]
mod tests;
