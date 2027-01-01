//! Post-order HLOD tree traversal, screen-error cut selection, prewarm sizing,
//! and UE 5.10-style 5-frame bidirectional GPU residency warmup gate.

use super::{
    History, PrewarmRequest, RepresentationConfig, RepresentationNode, RepresentationSelection,
};
use crate::streaming::StreamPlan;
use glam::{DVec2, DVec3};
use std::ops::Range;

pub(super) struct Visitor<'a, F> {
    pub(super) config: RepresentationConfig,
    pub(super) nodes: &'a [RepresentationNode],
    pub(super) history: &'a mut [History],
    pub(super) resident_pages: &'a [bool],
    pub(super) cold_archive_pages: &'a [bool],
    pub(super) has_cold_archive_pages: bool,
    pub(super) residency_gate_enabled: bool,
    pub(super) output: &'a mut RepresentationSelection,
    pub(super) frame: u64,
    pub(super) plan: &'a StreamPlan,
    pub(super) dt: Option<f32>,
    pub(super) has_active_retention: bool,
    pub(super) has_unready_detail_cell: F,
}

impl<F: Fn(DVec3, DVec3) -> bool> Visitor<'_, F> {
    fn prewarm_sizing(&self, n: &RepresentationNode) -> (f32, f32) {
        let radius = (n.max - n.min).length() * 0.5;
        let screen_size = self
            .plan
            .projections()
            .map(|(eye, focal)| {
                let dist = eye.distance(eye.clamp(n.min, n.max)).max(1.0);
                (2.0 * radius.max(1.0) / dist) * focal
            })
            .fold(1., f64::max)
            .min(2048.) as f32;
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
        let cfg = self.config;
        let base = f64::from(cfg.aggregate_m) * f64::from(1u32 << n.level);
        // One cut must satisfy every eye. Keep each projection paired with
        // its own distance so a distant telephoto cannot magnify a close eye.
        self.plan
            .projections()
            .map(|(eye, focal)| {
                let dist = eye.distance(eye.clamp(n.min, n.max));
                let cutoff = base.max(f64::from(n.error_m) * (focal / f64::from(cfg.max_error_px)));
                (dist, cutoff)
            })
            .min_by(|a, b| (a.0 - a.1).total_cmp(&(b.0 - b.1)))
            .expect("a stream plan has a primary view")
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

    pub(super) fn visit(&mut self, id: u32) {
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
            was_merged
                && self.plan.projections().all(|(eye, focal)| {
                    eye.distance(eye.clamp(n.min, n.max))
                        >= f64::from(n.error_m) * (focal / f64::from(cfg.max_error_px))
                })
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
