//! One immutable 3-state residency demand calculation for World Partition cells and HLOD.
//!
//! Aligns with UE 5.10 / 6.0 `UWorldPartitionRuntimeCellData`:
//! - Cell residency has 3 states: `Unloaded < Loaded < Activated`.
//! - Velocity + look-vector modulation (`r_d * r_theta`) prioritizes cells directly ahead of movement.
//! - Quantized pose hashing (`LocationQuantization = 4 m`, `RotationQuantization = 10 deg`) skips
//!   redundant grid scans when streaming sources remain within quantization buckets.

mod demand;
pub(crate) use demand::Demand;

use super::{ChunkResidency, StreamSources, StreamingConfig, StreamingSource};
use glam::{DVec2, DVec3};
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
    aspect: f32,
    height: u32,
}

#[inline]
fn ground(p: DVec3) -> DVec2 {
    DVec2::new(p.x, p.z)
}

#[inline]
fn smoothstep(t: f64) -> f64 {
    t * t * (3. - 2. * t)
}

#[inline]
fn box_directional_align(fwd: DVec2, delta: DVec2, half: DVec2, xz_dist_sq: f64) -> f64 {
    let dot_max = fwd.dot(delta) + fwd.abs().dot(half);
    if dot_max >= 0.0 {
        dot_max / xz_dist_sq.sqrt()
    } else {
        dot_max / (delta.abs() + half).length()
    }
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
                1. - smoothstep(t)
            },
            outer_cos,
            inv_width: (inner_cos - outer_cos).recip(),
            focal_factor: 0.5 / tan_v,
            aspect,
            height: 1080,
        }
    }

    pub fn with_height(mut self, height: u32) -> Self {
        self.height = height.max(1);
        self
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
        let align = box_directional_align(self.forward, delta, half, distance_sq);
        let t = ((align - self.outer_cos) * self.inv_width).clamp(0., 1.);
        self.omni_gain + (1. - self.omni_gain) * smoothstep(t)
    }
}

pub struct StreamPlan {
    pub(super) cfg: StreamingConfig,
    primary: CameraDemand,
    secondary: Vec<CameraDemand>,
}

// Keep each camera's lens, prediction and altitude together. Flattening
// secondary cameras into point sources loses their view-dependent demand.
struct CameraDemand {
    sources: StreamSources,
    view: StreamView,
    horizon: f32,
    max_hlod: f32,
    motion_axis: DVec2,
}

impl CameraDemand {
    fn new(cfg: StreamingConfig, sources: StreamSources, view: StreamView) -> Self {
        let horizon = cfg.hlod_horizon(sources);
        let extra = cfg.view_coverage.map_or(0., |c| c.hlod_ahead_m);
        let cap = cfg.elevated_horizon.map_or(f32::MAX, |h| h.max_radius_m);
        let max_hlod = (horizon + extra).min(cap);
        let vel = ground(sources.predicted - sources.view);
        let motion_axis = (view.forward + vel.normalize_or_zero()).normalize_or_zero();
        Self {
            sources,
            view,
            horizon,
            max_hlod,
            motion_axis,
        }
    }
}

impl StreamingConfig {
    pub fn plan(self, sources: StreamSources, view: StreamView) -> StreamPlan {
        StreamPlan {
            cfg: self,
            primary: CameraDemand::new(self, sources, view),
            secondary: Vec::new(),
        }
    }
}

impl StreamPlan {
    pub(crate) fn extend_views(&mut self, views: &[(StreamSources, StreamView)]) {
        self.secondary.extend(
            views
                .iter()
                .map(|&(sources, view)| CameraDemand::new(self.cfg, sources, view)),
        );
    }

    fn cameras(&self) -> impl Iterator<Item = &CameraDemand> {
        std::iter::once(&self.primary).chain(&self.secondary)
    }

    pub(crate) fn anchors(&self) -> impl Iterator<Item = StreamSources> + '_ {
        self.cameras().map(|camera| camera.sources)
    }

    pub(crate) fn projections(&self) -> impl Iterator<Item = (DVec3, f64)> + '_ {
        self.cameras().map(|camera| {
            let px = camera.view.focal_factor * f64::from(camera.view.height);
            // A position-only query has no lens. Stay conservative for teleports.
            (
                camera.sources.view,
                if px.is_finite() && px > 0. { px } else { 1080. },
            )
        })
    }
    pub(crate) fn retention(&self) -> f32 {
        self.cfg.view_coverage.map_or(0., |v| v.retention_s)
    }
    pub fn hlod_horizon(&self) -> f32 {
        self.secondary
            .iter()
            .fold(self.primary.horizon, |h, v| h.max(v.horizon))
    }

    /// Quantized state hash matching UE `UWorldPartitionStreamingPolicy::ComputeUpdateStreamingHash`.
    /// All views participate, including secondary lenses with stationary positions.
    pub(crate) fn quantized_hash(
        &self,
        extra: &[DVec3],
        weighted: &[StreamingSource],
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
        let rot_deg = f64::from(self.cfg.rotation_quantization_deg);
        let qdir = |unit: DVec3| {
            if rot_deg <= 1e-4 || unit == DVec3::ZERO {
                return unit.to_array().map(f64::to_bits);
            }
            let yaw = unit.z.atan2(unit.x).to_degrees();
            let pitch = unit.y.clamp(-1.0, 1.0).asin().to_degrees();
            [
                1,
                (yaw / rot_deg).floor() as i64 as u64,
                (pitch / rot_deg).floor() as i64 as u64,
            ]
        };
        self.secondary.len().hash(&mut h);
        for camera in self.cameras() {
            qpos(camera.sources.authority).hash(&mut h);
            qpos(camera.sources.view).hash(&mut h);
            qpos(camera.sources.predicted).hash(&mut h);
            qdir(camera.view.direction).hash(&mut h);
            camera.view.focal_factor.to_bits().hash(&mut h);
            camera.view.aspect.to_bits().hash(&mut h);
            camera.view.height.hash(&mut h);
            camera.horizon.to_bits().hash(&mut h);
        }
        extra.len().hash(&mut h);
        for &p in extra {
            qpos(p).hash(&mut h);
        }
        weighted.len().hash(&mut h);
        for &s in weighted {
            qpos(s.position).hash(&mut h);
            qdir(s.forward.normalize_or_zero()).hash(&mut h);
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
        let mut best = self.camera_reach(&self.primary, center, half, horizon, was);
        for camera in &self.secondary {
            if best == 0. {
                break;
            }
            best = best.max(self.camera_reach(camera, center, half, horizon, was));
        }
        best
    }

    fn camera_reach(
        &self,
        camera: &CameraDemand,
        center: DVec2,
        half: DVec2,
        horizon: bool,
        was: bool,
    ) -> f64 {
        let c = self.cfg;
        let base = if horizon {
            camera.horizon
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
        let limit = f64::from(camera.max_hlod);
        let inner = base.min(limit) + hold;
        let reach = |eye| {
            let delta = center - ground(eye);
            let distance_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
            if distance_sq <= inner * inner {
                return 0.;
            }
            let gain = camera.view.gain(delta, half, distance_sq);
            let radius = (base + f64::from(extra) * gain).min(limit);
            (radius - distance_sq.sqrt() + hold).min(0.)
        };
        let current = reach(camera.sources.view);
        if current == 0. || camera.sources.view == camera.sources.predicted {
            return current;
        }
        current.max(reach(camera.sources.predicted))
    }

    /// Cull against each viewport's own envelope. A single bounding box
    /// around separated cameras would visit the entire forest between them.
    pub(crate) fn overlaps_render_bounds(&self, min: DVec2, max: DVec2, prewarm: f32) -> bool {
        self.cameras().any(|camera| {
            let eye = ground(camera.sources.view);
            let ahead = ground(camera.sources.predicted);
            let radius =
                f64::from(camera.max_hlod) + f64::from(self.cfg.ring_hysteresis_m.max(prewarm));
            max.cmpge(eye.min(ahead) - radius).all() && min.cmple(eye.max(ahead) + radius).all()
        })
    }

    pub(super) fn search_radius(&self) -> f32 {
        let detail_ahead = self.cfg.view_coverage.map_or(0.0, |c| c.detail_ahead_m);
        self.cfg.preload_radius_m()
            + detail_ahead
            + self.cfg.ring_hysteresis_m
            + self.cfg.chunk_size_m
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Retention {
    activated: f32,
    loaded: f32,
}

impl Retention {
    /// Return whether a timer is holding a level above current demand.
    pub(crate) fn apply(
        &mut self,
        current: ChunkResidency,
        demand: &mut Demand,
        cfg: &StreamingConfig,
        dt: Option<f32>,
    ) -> bool {
        use ChunkResidency::*;
        let Some(coverage) = cfg.view_coverage else {
            return false;
        };
        // A synchronous placement or cut discards prior view history.
        let elapsed = dt.unwrap_or(coverage.retention_s);
        let requested = demand.state;
        for (level, timer) in [(Activated, &mut self.activated), (Loaded, &mut self.loaded)] {
            if requested >= level {
                *timer = coverage.retention_s;
            } else {
                *timer = (*timer - elapsed).max(0.);
                if *timer > 0. && current >= level {
                    demand.state = demand.state.max(level);
                }
            }
        }
        demand.state > requested
    }
}

#[cfg(test)]
mod tests;
