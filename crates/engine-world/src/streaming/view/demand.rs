//! Three-state cell residency demand evaluation, velocity/look-vector sorting priority,
//! and weighted `StreamingSource` anchor merging for `StreamPlan`.

use super::{StreamPlan, box_directional_align, ground};
use crate::streaming::{ChunkResidency, StreamingSource};
use glam::{DVec2, DVec3, IVec3};

pub(crate) struct Demand {
    pub state: ChunkResidency,
    pub distance_sq: f64,
    pub gain: f64,
    pub source_weight: f64,
    /// UE `RuntimeHashSet` velocity+direction modulated priority (`r_d * r_theta`, lower = urgent).
    pub sort_priority: f64,
}

#[inline]
fn box_distance_sq(
    center: DVec2,
    half: DVec2,
    y_span: Option<(f64, f64)>,
    eye: DVec3,
) -> (DVec2, f64, f64) {
    let delta = center - ground(eye);
    let xz_dist_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
    let dy = y_span.map_or(0.0, |(cy, hy)| ((cy - eye.y).abs() - hy).max(0.0));
    (delta, xz_dist_sq, xz_dist_sq + dy * dy)
}

impl StreamPlan {
    /// UE 5.10 `RuntimeHashSet` velocity+direction modulated sorting priority `r_d * r_theta` in `[0, 1]`.
    fn velocity_angle_priority(
        &self,
        src_pos: DVec2,
        axis: DVec2,
        cell_center: DVec2,
        half: DVec2,
        shape_radius: f64,
    ) -> f64 {
        let closest = src_pos.clamp(cell_center - half, cell_center + half);
        let cell_to_src = src_pos - closest;
        let dist_sq = cell_to_src.length_squared();
        let r_d = if shape_radius > 1e-3 {
            (dist_sq / (shape_radius * shape_radius)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if dist_sq <= 1e-6 || axis == DVec2::ZERO {
            return 0.0;
        }
        let n_c_to_s = cell_to_src / dist_sq.sqrt();
        // When cell lies directly ahead of axis, n_c_to_s = -axis => c_theta = -1 => r_theta = 0 (most urgent!).
        let c_theta = axis.dot(n_c_to_s).clamp(-1.0, 1.0);
        let r_theta = 0.5 * c_theta + 0.5;
        r_d * r_theta
    }

    /// Exact requested 3-state residency before temporal retention and per-frame budgets.
    pub fn target(&self, coord: IVec3, current: ChunkResidency, extra: &[DVec3]) -> ChunkResidency {
        self.demand(coord, current, extra).state
    }

    fn cell_box(
        &self,
        coord: IVec3,
        content_bounds: Option<[DVec3; 2]>,
    ) -> (DVec2, DVec2, Option<(f64, f64)>) {
        if let Some([bmin, bmax]) = content_bounds {
            let lo = bmin.min(bmax);
            let hi = bmin.max(bmax);
            let min_xz = ground(lo);
            let max_xz = ground(hi);
            let y_span = self
                .cfg
                .chunk_height_m
                .map(|_| ((lo.y + hi.y) * 0.5, (hi.y - lo.y) * 0.5));
            ((min_xz + max_xz) * 0.5, (max_xz - min_xz) * 0.5, y_span)
        } else {
            let size = f64::from(self.cfg.chunk_size_m);
            let y_span = self.cfg.chunk_height_m.map(|h| {
                let hf = f64::from(h);
                ((f64::from(coord.y) + 0.5) * hf, 0.5 * hf)
            });
            (
                (DVec2::new(f64::from(coord.x), f64::from(coord.z)) + DVec2::splat(0.5)) * size,
                DVec2::splat(0.5 * size),
                y_span,
            )
        }
    }

    pub(crate) fn demand(&self, coord: IVec3, current: ChunkResidency, extra: &[DVec3]) -> Demand {
        let (center, half, y_span) = self.cell_box(coord, None);
        self.demand_box(center, half, y_span, current, extra)
    }

    fn demand_box(
        &self,
        center: DVec2,
        half: DVec2,
        y_span: Option<(f64, f64)>,
        current: ChunkResidency,
        extra: &[DVec3],
    ) -> Demand {
        use ChunkResidency::*;
        let cfg = &self.cfg;
        let radius = |level, base: f32| {
            f64::from(
                base + if current >= level {
                    cfg.ring_hysteresis_m
                } else {
                    0.
                },
            )
        };

        let eval_anchor = |eye: DVec3, use_view: bool| -> Demand {
            let (delta, xz_dist_sq, distance_sq) = box_distance_sq(center, half, y_span, eye);
            let gain = if use_view {
                self.view.gain(delta, half, xz_dist_sq)
            } else {
                0.0
            };
            let detail_extra = if use_view {
                cfg.view_coverage
                    .map_or(0.0, |c| f64::from(c.detail_ahead_m) * gain)
            } else {
                0.0
            };
            let activate_r = radius(Activated, cfg.loading_range_m) + detail_extra;
            let load_r = radius(Loaded, cfg.preload_radius_m()) + detail_extra;
            let state = if distance_sq <= activate_r * activate_r {
                Activated
            } else if distance_sq <= load_r * load_r {
                Loaded
            } else {
                Unloaded
            };
            let sort_priority = self.velocity_angle_priority(
                ground(eye),
                if use_view {
                    self.motion_axis
                } else {
                    DVec2::ZERO
                },
                center,
                half,
                load_r.max(1.0),
            );
            Demand {
                state,
                distance_sq,
                gain,
                source_weight: if state != Unloaded { 1.0 } else { 0.0 },
                sort_priority,
            }
        };

        let mut best = eval_anchor(self.sources.view, true);
        if self.sources.predicted != self.sources.view {
            let ahead = eval_anchor(self.sources.predicted, true);
            if ahead.state > best.state
                || (ahead.state == best.state && ahead.sort_priority < best.sort_priority)
            {
                best.state = best.state.max(ahead.state);
                best.distance_sq = best.distance_sq.min(ahead.distance_sq);
                best.gain = best.gain.max(ahead.gain);
                best.source_weight = best.source_weight.max(ahead.source_weight);
                best.sort_priority = best.sort_priority.min(ahead.sort_priority);
            }
        }
        let mut merge_origin = |origin: DVec3| {
            let other = eval_anchor(origin, false);
            if other.state > best.state {
                best = other;
            } else if other.state == best.state {
                best.distance_sq = best.distance_sq.min(other.distance_sq);
                best.sort_priority = best.sort_priority.min(other.sort_priority);
            }
        };
        if self.sources.authority != self.sources.view {
            merge_origin(self.sources.authority);
        }
        for &origin in extra {
            merge_origin(origin);
        }
        best
    }

    fn eval_weighted_source(
        &self,
        src: StreamingSource,
        center: DVec2,
        half: DVec2,
        y_span: Option<(f64, f64)>,
        current: ChunkResidency,
    ) -> Option<Demand> {
        use ChunkResidency::*;
        if src.target_state == Unloaded {
            return None;
        }
        let (delta, xz_dist_sq, edge_dist_sq) = box_distance_sq(center, half, y_span, src.position);
        let fwd = ground(src.forward).normalize_or_zero();
        let gain = if fwd == DVec2::ZERO
            || src.sector_half_angle_rad >= std::f32::consts::PI - 1e-3
            || xz_dist_sq == 0.0
        {
            1.0
        } else {
            let align = box_directional_align(fwd, delta, half, xz_dist_sq);
            let cos_half = f64::from(src.sector_half_angle_rad.cos());
            if align >= cos_half {
                ((align - cos_half) / (1.0 - cos_half).max(1e-4)).clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        if gain <= 0.0 && src.sector_half_angle_rad < std::f32::consts::PI - 1e-3 {
            return None;
        }

        let cfg = &self.cfg;
        let hyst = |level| {
            if current >= level {
                f64::from(cfg.ring_hysteresis_m)
            } else {
                0.0
            }
        };
        let base_activate = if src.radius_override_m > 0.0 {
            f64::from(src.radius_override_m)
        } else {
            f64::from(cfg.loading_range_m)
        };
        let base_load = base_activate + f64::from(cfg.preload_margin_m);
        let activate_r = base_activate + hyst(Activated);
        let load_r = base_load + hyst(Loaded);

        let state = if src.target_state == Activated && edge_dist_sq <= activate_r * activate_r {
            Activated
        } else if edge_dist_sq <= load_r * load_r {
            Loaded
        } else {
            return None;
        };
        let sort_priority =
            self.velocity_angle_priority(ground(src.position), fwd, center, half, load_r.max(1.0));
        Some(Demand {
            state,
            distance_sq: edge_dist_sq,
            gain,
            source_weight: src.weight(),
            sort_priority,
        })
    }

    /// Evaluate combined 3-state demand across primary `StreamSources`, `SimulationOrigins` extra
    /// origins, and weighted `StreamingSource` anchors (`priority` 0..=255, radius override, sector
    /// cone, target_state). When `content_bounds` is supplied (LHGrid promoted cell), uses its exact
    /// loose XZ bounds.
    pub(crate) fn demand_with_sources(
        &self,
        coord: IVec3,
        content_bounds: Option<[DVec3; 2]>,
        current: ChunkResidency,
        extra: &[DVec3],
        sources: &[StreamingSource],
    ) -> Demand {
        let (center, half, y_span) = self.cell_box(coord, content_bounds);
        let mut best = self.demand_box(center, half, y_span, current, extra);
        for &src in sources {
            let Some(cand) = self.eval_weighted_source(src, center, half, y_span, current) else {
                continue;
            };
            if cand.state > best.state {
                best = cand;
            } else if cand.state == best.state
                && (cand.source_weight > best.source_weight
                    || ((cand.source_weight - best.source_weight).abs() < 1e-6
                        && cand.sort_priority < best.sort_priority))
            {
                best.source_weight = cand.source_weight;
                best.distance_sq = cand.distance_sq;
                best.gain = best.gain.max(cand.gain);
                best.sort_priority = cand.sort_priority;
            }
        }
        best
    }
}
