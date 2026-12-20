//! One immutable demand calculation for broad phase, scheduling and tools.
//! Visibility affects render residency. Simulation uses its own source set.
use super::{ChunkResidency, StreamSources, StreamingConfig, StreamingSource, SystemActivity};
use glam::{DVec2, DVec3, IVec3};

/// Additional visual coverage in the forward sector, in world metres.
/// The back and sides always keep the base radii.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewCoverage {
    pub detail_ahead_m: f32,
    pub proxy_ahead_m: f32,
    pub prediction_limit_m: f32,
    pub retention_s: f32,
}

impl ViewCoverage {
    pub(super) fn validate(self, cfg: &StreamingConfig) -> anyhow::Result<()> {
        let detail = cfg.prefetch_radius_m + self.detail_ahead_m;
        let proxy = cfg.proxy_radius_m + self.proxy_ahead_m;
        anyhow::ensure!(
            [
                self.detail_ahead_m,
                self.proxy_ahead_m,
                self.prediction_limit_m,
                self.retention_s,
                detail,
                proxy
            ]
            .into_iter()
            .all(|v| v.is_finite() && v >= 0.)
                && detail <= proxy
                && cfg
                    .elevated_horizon
                    .is_none_or(|h| detail <= h.max_radius_m),
            "invalid visual coverage or detail extends beyond proxy coverage"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamView {
    forward: DVec2,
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
    max_proxy: f32,
}

pub(crate) struct Demand {
    pub state: ChunkResidency,
    pub activity: SystemActivity,
    pub distance_sq: f64,
    pub gain: f64,
    pub source_weight: f64,
}

impl StreamingConfig {
    pub fn plan(self, sources: StreamSources, view: StreamView) -> StreamPlan {
        let mut cfg = self;
        cfg.proxy_radius_m = self.proxy_horizon(sources);
        let extra = self.view_coverage.map_or(0., |c| c.proxy_ahead_m);
        let cap = self.elevated_horizon.map_or(f32::MAX, |h| h.max_radius_m);
        let max_proxy = (cfg.proxy_radius_m + extra).min(cap);
        StreamPlan {
            cfg,
            sources,
            view,
            max_proxy,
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
    /// Signed distance to coverage, saturated at zero on the inside.
    /// Only nodes outside the omnidirectional band need a cone test.
    pub(crate) fn representation_reach(
        &self,
        center: DVec2,
        half: DVec2,
        horizon: bool,
        was: bool,
    ) -> f64 {
        let c = self.cfg;
        let base = if horizon {
            c.proxy_radius_m
        } else {
            c.prefetch_radius_m
        };
        let extra = c.view_coverage.map_or(0., |v| {
            if horizon {
                v.proxy_ahead_m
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
        let limit = f64::from(self.max_proxy);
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
    /// Broad phase of the render forest. Include both source positions,
    /// the largest possible sector, the outgoing band and cold prewarm.
    pub(crate) fn render_bounds(&self, prewarm: f32) -> (DVec2, DVec2) {
        let eye = ground(self.sources.view);
        let ahead = ground(self.sources.predicted);
        let radius = f64::from(self.max_proxy) + f64::from(self.cfg.ring_hysteresis_m.max(prewarm));
        (eye.min(ahead) - radius, eye.max(ahead) + radius)
    }
    pub fn proxy_horizon(&self) -> f32 {
        self.cfg.proxy_radius_m
    }

    pub(super) fn search_radius(&self) -> f32 {
        // The sparse index searches by cell coordinate. Include both ends of
        // a cell touching the boundary exactly, even at negative coordinates.
        self.max_proxy
            + if self.cfg.view_coverage.is_some() {
                self.cfg.chunk_size_m
            } else {
                0.
            }
    }

    /// Exact requested state before temporal retention and per-frame budgets.
    pub fn target(&self, coord: IVec3, current: ChunkResidency, extra: &[DVec3]) -> ChunkResidency {
        let was = if current == ChunkResidency::ActiveSim {
            SystemActivity::ALL
        } else {
            SystemActivity::NONE
        };
        self.demand(coord, current, was, extra).state
    }

    pub(crate) fn demand(
        &self,
        coord: IVec3,
        current: ChunkResidency,
        previous: SystemActivity,
        extra: &[DVec3],
    ) -> Demand {
        use ChunkResidency::*;
        let cfg = &self.cfg;
        let size = f64::from(cfg.chunk_size_m);
        let center =
            (DVec2::new(f64::from(coord.x), f64::from(coord.z)) + DVec2::splat(0.5)) * size;
        let sim_distance = |p| center.distance_squared(ground(p));
        let sim = extra
            .iter()
            .copied()
            .map(sim_distance)
            .fold(sim_distance(self.sources.simulation), f64::min);
        let radius = |level, base: f32| {
            f64::from(
                base + if current >= level {
                    cfg.ring_hysteresis_m
                } else {
                    0.
                },
            )
        };
        let ranges = cfg.ranges();
        let mut activity = ranges.at(sim, previous);
        if cfg.simulation.is_some() {
            // Keep query geometry for a Mover at the edge of an adjacent
            // cell. The separate body range is still tested at the center.
            let distance_to_cell = |p| {
                ((center - ground(p)).abs() - DVec2::splat(0.5 * size))
                    .max(DVec2::ZERO)
                    .length_squared()
            };
            let edge = extra
                .iter()
                .copied()
                .map(distance_to_cell)
                .fold(distance_to_cell(self.sources.simulation), f64::min);
            activity.mover = ranges.at(edge, previous).mover;
        }
        if activity.any() {
            return Demand {
                state: ActiveSim,
                activity,
                distance_sq: sim,
                gain: 0.,
                source_weight: 1.0,
            };
        }

        let visual = |eye| {
            let delta = center - ground(eye);
            let half = DVec2::splat(if cfg.view_coverage.is_some() {
                0.5 * size
            } else {
                0.
            });
            let distance_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
            let gain = self.view.gain(delta, half, distance_sq);
            let (detail_extra, proxy_extra) = cfg.view_coverage.map_or((0., 0.), |c| {
                (
                    f64::from(c.detail_ahead_m) * gain,
                    f64::from(c.proxy_ahead_m) * gain,
                )
            });
            let detail = radius(LoadedDormant, cfg.prefetch_radius_m) + detail_extra;
            let proxy = (radius(ProxyOnly, cfg.proxy_radius_m) + proxy_extra)
                .min(radius(ProxyOnly, self.max_proxy));
            let state = if distance_sq <= detail * detail {
                LoadedDormant
            } else if distance_sq <= proxy * proxy {
                ProxyOnly
            } else {
                Unloaded
            };
            Demand {
                state,
                activity,
                distance_sq,
                gain,
                source_weight: if state != Unloaded { 1.0 } else { 0.0 },
            }
        };
        let mut request = visual(self.sources.view);
        if self.sources.predicted != self.sources.view {
            let ahead = visual(self.sources.predicted);
            request.state = request.state.max(ahead.state);
            request.distance_sq = request.distance_sq.min(ahead.distance_sq);
            request.source_weight = request.source_weight.max(ahead.source_weight);
        }
        request
    }

    /// Evaluate combined demand across primary `StreamSources`, legacy `extra` origins,
    /// and weighted `StreamingSource` anchors (`priority` 0..=255, radius override, sector cone).
    pub(crate) fn demand_with_sources(
        &self,
        coord: IVec3,
        current: ChunkResidency,
        previous: SystemActivity,
        extra: &[DVec3],
        sources: &[StreamingSource],
    ) -> Demand {
        let mut best = self.demand(coord, current, previous, extra);
        if sources.is_empty() {
            return best;
        }
        use ChunkResidency::*;
        let cfg = &self.cfg;
        let size = f64::from(cfg.chunk_size_m);
        let center =
            (DVec2::new(f64::from(coord.x), f64::from(coord.z)) + DVec2::splat(0.5)) * size;
        let half = DVec2::splat(0.5 * size);
        let ranges = cfg.ranges();
        let hyst = |level| {
            if current >= level {
                f64::from(cfg.ring_hysteresis_m)
            } else {
                0.0
            }
        };

        for &src in sources {
            let w = src.weight();
            let delta = center - ground(src.position);
            let center_dist_sq = delta.length_squared();
            let edge_dist_sq = (delta.abs() - half).max(DVec2::ZERO).length_squared();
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

            let mut src_activity = SystemActivity::NONE;
            let src_state = if src.activates_simulation {
                if src.radius_override_m > 0.0 {
                    let r = f64::from(src.radius_override_m) + hyst(ActiveSim);
                    if center_dist_sq <= r * r {
                        src_activity = SystemActivity::ALL;
                        ActiveSim
                    } else {
                        Unloaded
                    }
                } else {
                    let act = ranges.at(center_dist_sq, previous);
                    if act.any() {
                        src_activity = act;
                        ActiveSim
                    } else {
                        Unloaded
                    }
                }
            } else {
                Unloaded
            };

            let (prefetch_r, proxy_r) = if src.radius_override_m > 0.0 {
                (
                    f64::from(src.radius_override_m) + hyst(LoadedDormant),
                    f64::from(src.radius_override_m) * 1.5 + hyst(ProxyOnly),
                )
            } else {
                (
                    f64::from(cfg.prefetch_radius_m) + hyst(LoadedDormant),
                    f64::from(cfg.proxy_radius_m) + hyst(ProxyOnly),
                )
            };

            let visual_state =
                if gain <= 0.0 && src.sector_half_angle_rad < std::f32::consts::PI - 1e-3 {
                    Unloaded
                } else if edge_dist_sq <= prefetch_r * prefetch_r {
                    LoadedDormant
                } else if edge_dist_sq <= proxy_r * proxy_r {
                    ProxyOnly
                } else {
                    Unloaded
                };

            let candidate_state = src_state.max(visual_state);
            if candidate_state == Unloaded {
                continue;
            }
            if src_activity.physics {
                best.activity.physics = true;
            }
            if src_activity.animation {
                best.activity.animation = true;
            }
            if src_activity.mover {
                best.activity.mover = true;
            }
            if src_activity.ai {
                best.activity.ai = true;
            }
            let cand_dist_sq = if candidate_state == ActiveSim {
                center_dist_sq
            } else {
                edge_dist_sq
            };
            if candidate_state > best.state {
                best.state = candidate_state;
                best.distance_sq = cand_dist_sq;
                best.gain = gain;
                best.source_weight = w;
            } else if candidate_state == best.state
                && (w > best.source_weight
                    || ((w - best.source_weight).abs() < 1e-6 && cand_dist_sq < best.distance_sq))
            {
                best.source_weight = w;
                best.distance_sq = cand_dist_sq;
                best.gain = best.gain.max(gain);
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

    /// Union residency target across all N concurrent viewports.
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

    /// Bounding union of all viewports' render broad-phase bounds.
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
    detail: f32,
    proxy: f32,
}

impl Retention {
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
        for (level, timer) in [
            (LoadedDormant, &mut self.detail),
            (ProxyOnly, &mut self.proxy),
        ] {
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
    use crate::{ChunkBlueprint, EntitySpawnDesc, World};
    use ChunkResidency::*;

    fn config() -> StreamingConfig {
        StreamingConfig {
            chunk_size_m: 16.,
            active_radius_m: 8.,
            prefetch_radius_m: 32.,
            proxy_radius_m: 64.,
            ring_hysteresis_m: 2.,
            view_coverage: Some(ViewCoverage {
                detail_ahead_m: 48.,
                proxy_ahead_m: 64.,
                prediction_limit_m: 32.,
                retention_s: 0.4,
            }),
            ..Default::default()
        }
    }
    fn lens(direction: DVec3) -> StreamView {
        StreamView::new(direction, 54_f32.to_radians(), 16. / 9.)
    }

    #[test]
    fn overhead_view_covers_all_azimuths_without_expanding_simulation() {
        let sources = StreamSources::camera(DVec3::Y * 86.);
        for axis in [DVec3::Y, -DVec3::Y, DVec3::new(0.01, -1., 0.)] {
            let plan = config().plan(sources, lens(axis));
            for dir in [IVec3::X, IVec3::NEG_X, IVec3::Z, IVec3::NEG_Z] {
                assert_eq!(plan.target(dir * 5, Unloaded, &[]), LoadedDormant);
                assert_eq!(plan.target(dir * 8, Unloaded, &[]), ProxyOnly);
            }
        }
        for query in [StreamView::default(), lens(DVec3::ZERO)] {
            assert_eq!(
                config()
                    .plan(sources, query)
                    .target(IVec3::X * 8, Unloaded, &[]),
                Unloaded
            );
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
        // The front edge is in the extended radius. The center is outside
        // the forward sector and beyond even the largest radius.
        let parent =
            plan.representation_reach(DVec2::new(104., 260.), DVec2::new(4., 260.), true, false);
        assert!(parent >= 0.);
        for z in [0., 50., 100., 260., 520.] {
            let child = plan.representation_reach(DVec2::new(103., z), DVec2::ZERO, true, false);
            assert!(parent >= child);
        }
    }

    #[test]
    fn coverage_uses_cell_edges_predicted_view_and_independent_simulation() -> anyhow::Result<()> {
        let mut cfg = config();
        let src = StreamSources::camera(DVec3::Z * 8.);
        let plan = cfg.plan(src, lens(DVec3::X));
        let state = |x| plan.target(IVec3::X * x, Unloaded, &[]);
        assert_eq!(state(0), ActiveSim);
        assert_eq!(state(5), LoadedDormant); // near edge at 80 m
        assert_eq!(state(6), ProxyOnly);
        assert_eq!(state(8), ProxyOnly);
        assert_eq!(state(9), Unloaded);
        assert_eq!(state(-3), LoadedDormant);
        assert_eq!(state(-4), ProxyOnly);
        assert_eq!(state(-6), Unloaded);
        let ahead = StreamSources {
            predicted: src.view + DVec3::X * 32.,
            ..src
        };
        let plan = cfg.plan(ahead, lens(DVec3::X));
        assert_eq!(plan.target(IVec3::X * 10, Unloaded, &[]), ProxyOnly);
        assert_eq!(plan.target(IVec3::X * 7, Unloaded, &[]), LoadedDormant);
        assert_eq!(plan.target(IVec3::X * 2, Unloaded, &[]), LoadedDormant);
        let origin = src.view + DVec3::X * 184.;
        assert_eq!(plan.target(IVec3::X * 11, Unloaded, &[origin]), ActiveSim);
        cfg.elevated_horizon = Some(crate::ElevatedHorizon {
            start_y_m: 0.,
            extra_radius_per_m: 2.,
            max_radius_m: 96.,
        });
        cfg.validate()?;
        let cap = cfg.plan(src, lens(DVec3::X));
        assert_eq!(cap.target(IVec3::X * 7, Unloaded, &[]), Unloaded);
        cfg.view_coverage.as_mut().unwrap().detail_ahead_m = 100.;
        assert!(cfg.validate().is_err());
        cfg.view_coverage.as_mut().unwrap().retention_s = f32::NAN;
        assert!(cfg.validate().is_err());
        Ok(())
    }

    #[test]
    fn a_short_turn_keeps_detail_but_never_keeps_simulation_or_survives_a_cut() -> anyhow::Result<()>
    {
        let mut w = World::new(config(), 1)?;
        let src = StreamSources::camera(DVec3::Z * 8.);
        for x in [0, 4, 7] {
            let coord = IVec3::X * x;
            let pos = w.chunk_origin(coord) + DVec3::splat(8.);
            w.register_chunk_blueprint(ChunkBlueprint {
                coord,
                shared_entities: vec![EntitySpawnDesc {
                    world_position: pos,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        let front = lens(DVec3::X);
        let back = lens(-DVec3::X);
        let before = w.stream_sync_view(src, front, None)?;
        assert_eq!(
            (
                before.active_chunks,
                before.dormant_chunks,
                before.proxy_chunks
            ),
            (1, 1, 1)
        );
        let moved = StreamSources {
            simulation: DVec3::Z * 500.,
            ..src
        };
        let short = w.stream_frame_view(moved, back, 1, Some(0.2))?;
        assert_eq!(
            (
                short.active_chunks,
                short.dormant_chunks,
                short.proxy_chunks
            ),
            (0, 2, 1)
        );
        assert_eq!(short.pending_reads, 0);
        assert_eq!(
            w.stream_frame_view(src, front, 2, Some(0.1))?
                .committed_entities,
            0
        );
        let long = w.stream_frame_view(src, back, 3, Some(0.45))?;
        assert_eq!(
            (long.active_chunks, long.dormant_chunks, long.proxy_chunks),
            (1, 0, 1)
        );
        assert_eq!(
            (long.chunks_unloaded_this_frame, long.pending_reads),
            (2, 0)
        );
        w.stream_sync_view(src, front, None)?;
        let cut = w.stream_frame_view(src, back, 4, None)?;
        assert_eq!((cut.dormant_chunks, cut.proxy_chunks), (0, 1));

        // Recording must select the same coverage as the live camera.
        w.stream_sync_view(src, front, None)?;
        let turn = w.stream_sync_view(moved, back, Some(0.2))?;
        assert_eq!(
            (turn.active_chunks, turn.dormant_chunks, turn.proxy_chunks),
            (
                short.active_chunks,
                short.dormant_chunks,
                short.proxy_chunks
            )
        );
        let cut = w.stream_sync_view(src, back, None)?;
        assert_eq!((cut.dormant_chunks, cut.proxy_chunks), (0, 1));
        assert!(w.stream_sync_view(src, back, Some(f32::NAN)).is_err());
        Ok(())
    }

    #[test]
    fn sparse_index_covers_the_forward_boundary_and_releases_old_coverage() -> anyhow::Result<()> {
        let mut w = World::new(config(), 1)?;
        for x in -3000..3000 {
            w.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::X * x,
                ..Default::default()
            });
        }
        let src = StreamSources::camera(DVec3::Z * 8.);
        w.stream_sync_view(src, lens(-DVec3::X), None)?;
        assert_eq!(w.chunk(IVec3::X * -9).unwrap().residency, ProxyOnly);
        assert!(w.chunk(IVec3::X * -10).is_none());
        let far = StreamSources::camera(DVec3::X * 16000. + src.view);
        w.stream_sync_view(far, lens(DVec3::X), None)?;
        assert!(w.chunk(IVec3::X * -9).is_none());
        assert_eq!(w.chunk(IVec3::X * 1008).unwrap().residency, ProxyOnly);
        Ok(())
    }

    #[test]
    fn multi_view_stream_plan_takes_union_across_split_screen_cameras() {
        let cfg = config();
        let cam_a = (
            StreamSources::camera(DVec3::new(8.0, 0.0, 8.0)),
            lens(DVec3::X),
        );
        let cam_b = (
            StreamSources::camera(DVec3::new(1000.0, 0.0, 8.0)),
            lens(-DVec3::X),
        );
        let multi = MultiViewStreamPlan::new(cfg, &[cam_a, cam_b]);
        assert_eq!(multi.target(IVec3::ZERO, Unloaded, &[]), ActiveSim);
        assert_eq!(multi.target(IVec3::X * 62, Unloaded, &[]), ActiveSim);
        assert_eq!(multi.target(IVec3::X * 30, Unloaded, &[]), Unloaded);
        let (lo, hi) = multi.render_bounds(10.0);
        assert!(lo.x < 0.0 && hi.x > 1000.0);
    }
}
