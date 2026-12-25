//! One immutable 3-state residency demand calculation for World Partition cells and HLOD.
//!
//! Aligns with UE 5.10 / 6.0 `UWorldPartitionRuntimeCellData`:
//! - Cell residency has 3 states: `Unloaded < Loaded < Activated`.
//! - Velocity + look-vector modulation (`r_d * r_theta`) prioritizes cells directly ahead of movement.
//! - Quantized pose hashing (`LocationQuantization = 4 m`, `RotationQuantization = 10 deg`) skips
//!   redundant grid scans when streaming sources remain within quantization buckets.

use super::{ChunkResidency, StreamSources, StreamingConfig, StreamingSource};
use glam::{DVec2, DVec3, IVec3};
use std::hash::{Hash, Hasher};

/// Additional forward-sector visual coverage in world metres.
/// The back and sides always keep the base radii.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewCoverage {
    pub detail_ahead_m: f32,
    #[serde(alias = "proxy_ahead_m")]
    pub hlod_ahead_m: f32,
    pub prediction_limit_m: f32,
    pub retention_s: f32,
}

impl ViewCoverage {
    pub(super) fn validate(self, cfg: &StreamingConfig) -> anyhow::Result<()> {
        let detail = cfg.loading_range_m + self.detail_ahead_m;
        let hlod = cfg.hlod_horizon_m + self.hlod_ahead_m;
        anyhow::ensure!(
            [
                self.detail_ahead_m,
                self.hlod_ahead_m,
                self.prediction_limit_m,
                self.retention_s,
                detail,
                hlod
            ]
            .into_iter()
            .all(|v| v.is_finite() && v >= 0.)
                && detail <= hlod
                && cfg
                    .elevated_horizon
                    .is_none_or(|h| detail <= h.max_radius_m),
            "invalid visual coverage or detail extends beyond HLOD horizon"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamView {
    forward: DVec2,
    direction: DVec3,
    outer_cos: f64,
    inv_width: f64,
    omni_gain: f64,
    focal_factor: f64,
    height: u32,
}

fn ground(p: DVec3) -> DVec2 {
    DVec2::new(p.x, p.z)
}

impl StreamView {
    pub fn new(direction: DVec3, fov_y_rad: f32, aspect: f32) -> Self {
        // Project both frustum edges onto the partition plane. Near the
        // vertical, horizontal FOV alone misses visible cells behind the eye.
        let tan_v = (f64::from(fov_y_rad) * 0.5).tan();
        let unit = direction.normalize_or_zero();
        let planar = ground(unit);
        let front = planar.length() - unit.y.abs() * tan_v;
        let half = (tan_v * f64::from(aspect)).atan2(front.max(0.));
        // Before a vertical ray enters the frustum, broaden continuously to
        // all azimuths. Look direction then stays well-defined at the pole.
        let t = (front * 6.).clamp(0., 1.);
        let inner_cos = (half + 12_f64.to_radians()).cos();
        let outer_cos = (half + 45_f64.to_radians()).cos();
        Self {
            forward: planar.normalize_or_zero(),
            direction: unit,
            omni_gain: if unit == DVec3::ZERO {
                0.
            } else {
                1. - t * t * (3. - 2. * t)
            },
            outer_cos,
            inv_width: (inner_cos - outer_cos).recip(),
            focal_factor: 0.5 / tan_v,
            height: 1080,
        }
    }

    pub fn with_height(mut self, height: u32) -> Self {
        self.height = height.max(1);
        self
    }

    /// Quantized yaw/pitch bucket for UE `ComputeUpdateStreamingHash` early-out.
    pub(crate) fn quantized_orientation(self, deg: f32) -> (i32, i32) {
        if self.direction == DVec3::ZERO || deg <= 1e-4 {
            return (0, 0);
        }
        let yaw = self.direction.z.atan2(self.direction.x).to_degrees();
        let pitch = self.direction.y.clamp(-1.0, 1.0).asin().to_degrees();
        let q = f64::from(deg);
        ((yaw / q).floor() as i32, (pitch / q).floor() as i32)
    }

    // Conservative upper bound on dot(forward, normalize(point)) over an
    // entire cell. It is monotone under AABB inclusion, so a wide HLOD
    // parent cannot hide a forward-facing child at the edge of a turn.
    fn gain(self, delta: DVec2, half: DVec2, distance_sq: f64) -> f64 {
        if self.forward == DVec2::ZERO {
            return self.omni_gain;
        }
        if distance_sq == 0. {
            return 1.;
        }
        let dot_max = self.forward.dot(delta) + self.forward.abs().dot(half);
        let align = if dot_max >= 0. {
            dot_max / distance_sq.sqrt()
        } else {
            dot_max / (delta.abs() + half).length()
        };
        let t = ((align - self.outer_cos) * self.inv_width).clamp(0., 1.);
        self.omni_gain + (1. - self.omni_gain) * t * t * (3. - 2. * t)
    }
}

pub struct StreamPlan {
    pub(super) cfg: StreamingConfig,
    pub(super) sources: StreamSources,
    view: StreamView,
    max_hlod: f32,
    motion_axis: DVec2,
}

pub(crate) struct Demand {
    pub state: ChunkResidency,
    pub distance_sq: f64,
    pub gain: f64,
    pub source_weight: f64,
    /// UE `RuntimeHashSet` velocity+direction modulated priority (`r_d * r_theta`, lower = urgent).
    pub sort_priority: f64,
}

impl StreamingConfig {
    pub fn plan(self, sources: StreamSources, view: StreamView) -> StreamPlan {
        let mut cfg = self;
        cfg.hlod_horizon_m = self.hlod_horizon(sources);
        let extra = self.view_coverage.map_or(0., |c| c.hlod_ahead_m);
        let cap = self.elevated_horizon.map_or(f32::MAX, |h| h.max_radius_m);
        let max_hlod = (cfg.hlod_horizon_m + extra).min(cap);
        let vel = ground(sources.predicted - sources.view);
        let motion_axis = (view.forward + vel.normalize_or_zero()).normalize_or_zero();
        StreamPlan {
            cfg,
            sources,
            view,
            max_hlod,
            motion_axis,
        }
    }
}

impl StreamPlan {
    pub(crate) fn focal_px(&self) -> f64 {
        // A position-only query has no lens. Stay conservative for explicit teleports.
        let px = self.view.focal_factor * f64::from(self.view.height);
        if px.is_finite() && px > 0. { px } else { 1080. }
    }
    pub(crate) fn eye(&self) -> DVec3 {
        self.sources.view
    }
    pub(crate) fn retention(&self) -> f32 {
        self.cfg.view_coverage.map_or(0., |v| v.retention_s)
    }
    pub fn hlod_horizon(&self) -> f32 {
        self.cfg.hlod_horizon_m
    }

    /// Quantized state hash matching UE `UWorldPartitionStreamingPolicy::ComputeUpdateStreamingHash`.
    /// Accepts base and transient streaming sources as separate slices to avoid per-frame allocations
    /// before the `can_skip` fast path.
    pub(crate) fn quantized_hash(
        &self,
        extra: &[DVec3],
        weighted_base: &[StreamingSource],
        weighted_transient: &[StreamingSource],
        epoch: u64,
    ) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        epoch.hash(&mut h);
        let q = f64::from(self.cfg.location_quantization_m);
        let qpos = |p: DVec3| {
            if q <= 1e-4 {
                (p.x.to_bits(), p.y.to_bits(), p.z.to_bits())
            } else {
                (
                    (p.x / q).floor() as i64 as u64,
                    (p.y / q).floor() as i64 as u64,
                    (p.z / q).floor() as i64 as u64,
                )
            }
        };
        qpos(self.sources.authority).hash(&mut h);
        qpos(self.sources.view).hash(&mut h);
        qpos(self.sources.predicted).hash(&mut h);
        self.view
            .quantized_orientation(self.cfg.rotation_quantization_deg)
            .hash(&mut h);
        self.view.height.hash(&mut h);
        self.cfg.hlod_horizon_m.to_bits().hash(&mut h);
        extra.len().hash(&mut h);
        for &p in extra {
            qpos(p).hash(&mut h);
        }
        (weighted_base.len() + weighted_transient.len()).hash(&mut h);
        let rot_deg = f64::from(self.cfg.rotation_quantization_deg);
        let qdir = |dir: DVec3| -> (u8, i32, i32) {
            let unit = dir.normalize_or_zero();
            if unit == DVec3::ZERO {
                return (0, 0, 0);
            }
            if rot_deg <= 1e-4 {
                return (
                    1,
                    (unit.x * 1e6).round() as i32,
                    (unit.z * 1e6).round() as i32,
                );
            }
            let yaw = unit.z.atan2(unit.x).to_degrees();
            let pitch = unit.y.clamp(-1.0, 1.0).asin().to_degrees();
            (
                2,
                (yaw / rot_deg).floor() as i32,
                (pitch / rot_deg).floor() as i32,
            )
        };
        for &s in weighted_base.iter().chain(weighted_transient.iter()) {
            qpos(s.position).hash(&mut h);
            qdir(s.forward).hash(&mut h);
            s.sector_half_angle_rad.to_bits().hash(&mut h);
            s.priority.hash(&mut h);
            s.target_state.hash(&mut h);
            s.radius_override_m.to_bits().hash(&mut h);
        }
        h.finish()
    }

    /// Signed distance to HLOD/detail visual coverage, saturated at zero on the inside.
    pub(crate) fn representation_reach(
        &self,
        center: DVec2,
        half: DVec2,
        horizon: bool,
        was: bool,
    ) -> f64 {
        let c = self.cfg;
        let base = if horizon {
            c.hlod_horizon_m
        } else {
            c.loading_range_m
        };
        let extra = c.view_coverage.map_or(0., |v| {
            if horizon {
                v.hlod_ahead_m
            } else {
                v.detail_ahead_m
            }
        });
        let hold = if was {
            f64::from(c.ring_hysteresis_m)
        } else {
            0.
        };
        let base = f64::from(base);
        let limit = f64::from(self.max_hlod);
        let inner = base.min(limit) + hold;
        let reach = |eye| {
            let delta = center - ground(eye);
            let distance_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
            if distance_sq <= inner * inner {
                return 0.;
            }
            let gain = self.view.gain(delta, half, distance_sq);
            let radius = (base + f64::from(extra) * gain).min(limit);
            (radius - distance_sq.sqrt() + hold).min(0.)
        };
        let current = reach(self.sources.view);
        if current == 0. || self.sources.view == self.sources.predicted {
            return current;
        }
        current.max(reach(self.sources.predicted))
    }

    /// Broad phase of the HLOD representation forest.
    pub(crate) fn render_bounds(&self, prewarm: f32) -> (DVec2, DVec2) {
        let eye = ground(self.sources.view);
        let ahead = ground(self.sources.predicted);
        let radius = f64::from(self.max_hlod) + f64::from(self.cfg.ring_hysteresis_m.max(prewarm));
        (eye.min(ahead) - radius, eye.max(ahead) + radius)
    }

    pub(super) fn search_radius(&self) -> f32 {
        let detail_ahead = self.cfg.view_coverage.map_or(0.0, |c| c.detail_ahead_m);
        self.cfg.preload_radius_m()
            + detail_ahead
            + self.cfg.ring_hysteresis_m
            + self.cfg.chunk_size_m
    }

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

    pub(crate) fn demand(&self, coord: IVec3, current: ChunkResidency, extra: &[DVec3]) -> Demand {
        let size = f64::from(self.cfg.chunk_size_m);
        let center =
            (DVec2::new(f64::from(coord.x), f64::from(coord.z)) + DVec2::splat(0.5)) * size;
        let half = DVec2::splat(0.5 * size);
        let y_span = self.cfg.chunk_height_m.map(|h| {
            let hf = f64::from(h);
            ((f64::from(coord.y) + 0.5) * hf, 0.5 * hf)
        });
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
            let eye_xz = ground(eye);
            let delta = center - eye_xz;
            let xz_dist_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
            let dy = y_span.map_or(0.0, |(cy, hy)| ((cy - eye.y).abs() - hy).max(0.0));
            let distance_sq = xz_dist_sq + dy * dy;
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
                eye_xz,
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
        if self.sources.authority != self.sources.view {
            let auth = eval_anchor(self.sources.authority, false);
            if auth.state > best.state {
                best = auth;
            } else if auth.state == best.state {
                best.distance_sq = best.distance_sq.min(auth.distance_sq);
                best.sort_priority = best.sort_priority.min(auth.sort_priority);
            }
        }
        for &origin in extra {
            let other = eval_anchor(origin, false);
            if other.state > best.state {
                best = other;
            } else if other.state == best.state {
                best.distance_sq = best.distance_sq.min(other.distance_sq);
                best.sort_priority = best.sort_priority.min(other.sort_priority);
            }
        }
        best
    }

    /// Evaluate combined 3-state demand across primary `StreamSources`, legacy `extra` origins,
    /// and weighted `StreamingSource` anchors (`priority` 0..=255, radius override, sector cone, target_state).
    /// When `content_bounds` is supplied (LHGrid promoted cell), uses its exact loose XZ bounds.
    pub(crate) fn demand_with_sources(
        &self,
        coord: IVec3,
        content_bounds: Option<[DVec3; 2]>,
        current: ChunkResidency,
        extra: &[DVec3],
        sources: &[StreamingSource],
    ) -> Demand {
        let (center, half, y_span) = if let Some([bmin, bmax]) = content_bounds {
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
        };
        let mut best = self.demand_box(center, half, y_span, current, extra);
        if sources.is_empty() {
            return best;
        }
        use ChunkResidency::*;
        let cfg = &self.cfg;
        let hyst = |level| {
            if current >= level {
                f64::from(cfg.ring_hysteresis_m)
            } else {
                0.0
            }
        };

        for &src in sources {
            if src.target_state == Unloaded {
                continue;
            }
            let w = src.weight();
            let src_xz = ground(src.position);
            let delta = center - src_xz;
            let xz_dist_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
            let dy = y_span.map_or(0.0, |(cy, hy)| ((cy - src.position.y).abs() - hy).max(0.0));
            let edge_dist_sq = xz_dist_sq + dy * dy;
            let fwd = ground(src.forward).normalize_or_zero();
            let gain = if fwd == DVec2::ZERO
                || src.sector_half_angle_rad >= std::f32::consts::PI - 1e-3
                || edge_dist_sq == 0.0
            {
                1.0
            } else {
                let dot_max = fwd.dot(delta) + fwd.abs().dot(half);
                let align = if dot_max >= 0.0 {
                    dot_max / edge_dist_sq.sqrt()
                } else {
                    dot_max / (delta.abs() + half).length()
                };
                let cos_half = f64::from(src.sector_half_angle_rad.cos());
                if align >= cos_half {
                    ((align - cos_half) / (1.0 - cos_half).max(1e-4)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            if gain <= 0.0 && src.sector_half_angle_rad < std::f32::consts::PI - 1e-3 {
                continue;
            }

            let base_activate = if src.radius_override_m > 0.0 {
                f64::from(src.radius_override_m)
            } else {
                f64::from(cfg.loading_range_m)
            };
            let base_load = base_activate + f64::from(cfg.preload_margin_m);
            let activate_r = base_activate + hyst(Activated);
            let load_r = base_load + hyst(Loaded);

            let candidate_state =
                if src.target_state == Activated && edge_dist_sq <= activate_r * activate_r {
                    Activated
                } else if edge_dist_sq <= load_r * load_r {
                    Loaded
                } else {
                    Unloaded
                };
            if candidate_state == Unloaded {
                continue;
            }
            let sort_priority =
                self.velocity_angle_priority(src_xz, fwd, center, half, load_r.max(1.0));
            if candidate_state > best.state {
                best.state = candidate_state;
                best.distance_sq = edge_dist_sq;
                best.gain = gain;
                best.source_weight = w;
                best.sort_priority = sort_priority;
            } else if candidate_state == best.state
                && (w > best.source_weight
                    || ((w - best.source_weight).abs() < 1e-6
                        && sort_priority < best.sort_priority))
            {
                best.source_weight = w;
                best.distance_sq = edge_dist_sq;
                best.gain = best.gain.max(gain);
                best.sort_priority = sort_priority;
            }
        }
        best
    }
}

/// Concurrent multi-viewport streaming plan (split-screen, picture-in-picture, portals,
/// or security cameras): takes the union across N active `(StreamSources, StreamView)` cameras.
pub struct MultiViewStreamPlan {
    plans: Vec<StreamPlan>,
}

impl MultiViewStreamPlan {
    pub fn new(cfg: StreamingConfig, views: &[(StreamSources, StreamView)]) -> Self {
        let plans = views
            .iter()
            .map(|&(sources, view)| cfg.plan(sources, view))
            .collect();
        Self { plans }
    }

    pub fn plans(&self) -> &[StreamPlan] {
        &self.plans
    }

    /// Union 3-state residency target across all N concurrent viewports.
    pub fn target(&self, coord: IVec3, current: ChunkResidency, extra: &[DVec3]) -> ChunkResidency {
        self.plans
            .iter()
            .map(|p| p.target(coord, current, extra))
            .max()
            .unwrap_or(ChunkResidency::Unloaded)
    }

    /// Union HLOD representation signed reach across all N concurrent viewports.
    pub fn representation_reach(
        &self,
        center: DVec2,
        half: DVec2,
        horizon: bool,
        was: bool,
    ) -> f64 {
        self.plans
            .iter()
            .map(|p| p.representation_reach(center, half, horizon, was))
            .fold(f64::NEG_INFINITY, f64::max)
    }

    /// Bounding union of all viewports' HLOD broad-phase bounds.
    pub fn render_bounds(&self, prewarm: f32) -> (DVec2, DVec2) {
        let mut iter = self.plans.iter().map(|p| p.render_bounds(prewarm));
        let Some((mut lo, mut hi)) = iter.next() else {
            return (DVec2::ZERO, DVec2::ZERO);
        };
        for (a, b) in iter {
            lo = lo.min(a);
            hi = hi.max(b);
        }
        (lo, hi)
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Retention {
    activated: f32,
    loaded: f32,
}

impl Retention {
    pub(super) fn is_ticking(self) -> bool {
        self.activated > 0.0 || self.loaded > 0.0
    }

    pub(super) fn apply(
        &mut self,
        current: ChunkResidency,
        demand: &mut Demand,
        cfg: &StreamingConfig,
        dt: Option<f32>,
    ) {
        use ChunkResidency::*;
        let Some(coverage) = cfg.view_coverage else {
            return;
        };
        // A synchronous placement or cut discards prior view history.
        let elapsed = dt.unwrap_or(coverage.retention_s);
        let requested = demand.state;
        for (level, timer) in [(Activated, &mut self.activated), (Loaded, &mut self.loaded)] {
            if requested >= level {
                *timer = coverage.retention_s;
            } else {
                *timer = (*timer - elapsed).max(0.);
                if current >= level && *timer > 0. {
                    demand.state = demand.state.max(level);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChunkResidency::*;

    fn config() -> StreamingConfig {
        StreamingConfig {
            chunk_size_m: 128.,
            loading_range_m: 128.,
            preload_margin_m: 128.,
            hlod_horizon_m: 512.,
            ring_hysteresis_m: 16.,
            view_coverage: Some(ViewCoverage {
                detail_ahead_m: 128.,
                hlod_ahead_m: 128.,
                prediction_limit_m: 64.,
                retention_s: 0.4,
            }),
            ..Default::default()
        }
    }
    fn lens(direction: DVec3) -> StreamView {
        StreamView::new(direction, 54_f32.to_radians(), 16. / 9.)
    }

    #[test]
    fn overhead_view_covers_all_azimuths_in_three_states() {
        // Place overhead camera at center of cell (0,0) = (64, 86, 64) for symmetric cell distances:
        // activate_r = 128 + 128 = 256m, load_r = 384m.
        // dir*2 edge dist = 192m (Activated), dir*3 = 320m (Loaded), dir*4 = 448m (Unloaded).
        let sources = StreamSources::camera(DVec3::new(64., 86., 64.));
        for axis in [DVec3::Y, -DVec3::Y, DVec3::new(0.01, -1., 0.)] {
            let plan = config().plan(sources, lens(axis));
            for dir in [IVec3::X, IVec3::NEG_X, IVec3::Z, IVec3::NEG_Z] {
                assert_eq!(plan.target(dir * 2, Unloaded, &[]), Activated);
                assert_eq!(plan.target(dir * 3, Unloaded, &[]), Loaded);
                assert_eq!(plan.target(dir * 4, Unloaded, &[]), Unloaded);
            }
        }
    }

    #[test]
    fn pitching_over_a_visible_cell_never_drops_coverage_at_the_pole() {
        let mut previous = 0.;
        for i in 0..=900 {
            let (s, c) = (i as f64 * 0.1).to_radians().sin_cos();
            let view = lens(DVec3::new(c, -s, 0.));
            let gain = view.gain(-DVec2::X, DVec2::ZERO, 1.);
            assert!(gain >= previous && gain - previous < 0.02);
            previous = gain;
        }
        assert_eq!(previous, 1.);
    }

    #[test]
    fn a_wide_parent_off_axis_cannot_reject_an_in_view_descendant() {
        let plan = config().plan(StreamSources::camera(DVec3::ZERO), lens(DVec3::X));
        let parent =
            plan.representation_reach(DVec2::new(560., 260.), DVec2::new(64., 260.), true, false);
        assert!(parent >= 0.);
        for z in [0., 50., 100., 260., 520.] {
            let child = plan.representation_reach(DVec2::new(550., z), DVec2::ZERO, true, false);
            assert!(parent >= child);
        }
    }

    #[test]
    fn forward_cell_gets_higher_velocity_angle_priority_than_rear_cell() {
        let cfg = StreamingConfig::default();
        let src = StreamSources {
            authority: DVec3::ZERO,
            view: DVec3::ZERO,
            predicted: DVec3::X * 32.0,
        };
        let plan = cfg.plan(src, lens(DVec3::X));
        let front = plan.demand(IVec3::new(2, 0, 0), Unloaded, &[]);
        let rear = plan.demand(IVec3::new(-3, 0, 0), Unloaded, &[]);
        assert!(front.sort_priority < rear.sort_priority);
    }

    #[test]
    fn quantized_hash_ignores_sub_threshold_jitter_and_detects_real_motion() {
        let cfg = StreamingConfig::default(); // 4m, 10 deg
        let p0 = cfg.plan(
            StreamSources::camera(DVec3::new(1.0, 0.0, 1.0)),
            lens(DVec3::X),
        );
        let p1 = cfg.plan(
            StreamSources::camera(DVec3::new(2.5, 0.0, 2.5)),
            lens(DVec3::X),
        );
        let p2 = cfg.plan(
            StreamSources::camera(DVec3::new(6.0, 0.0, 1.0)),
            lens(DVec3::X),
        );
        assert_eq!(
            p0.quantized_hash(&[], &[], &[], 1),
            p1.quantized_hash(&[], &[], &[], 1)
        );
        assert_ne!(
            p0.quantized_hash(&[], &[], &[], 1),
            p2.quantized_hash(&[], &[], &[], 1)
        );

        let sector_east = StreamingSource {
            position: DVec3::ZERO,
            forward: DVec3::X,
            priority: 10,
            radius_override_m: 128.0,
            sector_half_angle_rad: std::f32::consts::FRAC_PI_4,
            target_state: Activated,
        };
        let sector_north = StreamingSource {
            forward: DVec3::Z,
            ..sector_east
        };
        let sector_wide = StreamingSource {
            sector_half_angle_rad: std::f32::consts::FRAC_PI_2,
            ..sector_east
        };
        assert_ne!(
            p0.quantized_hash(&[], &[sector_east], &[], 1),
            p0.quantized_hash(&[], &[sector_north], &[], 1),
            "rotating a sector streaming source in place must invalidate quantized_hash"
        );
        assert_ne!(
            p0.quantized_hash(&[], &[sector_east], &[], 1),
            p0.quantized_hash(&[], &[sector_wide], &[], 1),
            "changing sector_half_angle_rad must invalidate quantized_hash"
        );
        // Base + transient split must hash identically to a single concatenated slice.
        assert_eq!(
            p0.quantized_hash(&[], &[sector_east], &[sector_north], 1),
            p0.quantized_hash(&[], &[sector_east, sector_north], &[], 1),
        );
    }
}
