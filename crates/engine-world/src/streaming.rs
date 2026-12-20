//! World Partition uses the same sources for entity layers, independent
//! simulation masks and the spatial render index. Only the first owns ECS rows.

mod activation;
pub use activation::{ActivationBand, SimulationDomain, SimulationRanges, SystemActivity};
mod cell;
mod index;
mod queue;
mod view;
use crate::world::EntitySpawnDesc;
use glam::{DVec3, IVec3};
pub(crate) use index::{StreamIndex, Transition};
pub(crate) use queue::StreamQueue;
use view::Demand;
pub use view::{MultiViewStreamPlan, StreamPlan, StreamView, ViewCoverage};

/// Horizontal chunk ownership for both scene authoring and live migration.
pub fn chunk_coord(position: DVec3, chunk_size_m: f32) -> IVec3 {
    let size = f64::from(chunk_size_m);
    IVec3::new(
        (position.x / size).floor() as i32,
        0,
        (position.z / size).floor() as i32,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChunkResidency {
    Unloaded = 0,
    /// Shared and optional far-only ECS rows, no simulation.
    ProxyOnly = 1,
    /// Mid prefetch ring: full entities staged in pre-allocated 64 KiB blocks, dormant.
    LoadedDormant = 2,
    /// At least one simulation domain needs this cell. Consult its activity mask.
    ActiveSim = 3,
}

/// Optional, in the same world-space height datum as the scene. Only HLOD expands.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElevatedHorizon {
    pub start_y_m: f64,
    pub extra_radius_per_m: f32,
    pub max_radius_m: f32,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamingConfig {
    pub chunk_size_m: f32,
    /// Default activation band for scenes without explicit simulation ranges.
    pub active_radius_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simulation: Option<SimulationRanges>,
    pub prefetch_radius_m: f32,
    pub proxy_radius_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated_horizon: Option<ElevatedHorizon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_coverage: Option<ViewCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub representation: Option<crate::RepresentationConfig>,
    pub ring_hysteresis_m: f32,
    pub migration_hysteresis_m: f32,
    /// Worker count shared by world cells, render aggregates and geometry pages.
    pub io_workers: usize,
    /// Bound transitions and hidden entity construction independently.
    pub max_transitions_per_frame: usize,
    pub max_spawns_per_frame: usize,
    pub commit_budget_ms: f32,
    pub lookahead_s: f32,
    #[serde(default)]
    pub slow_streaming: SlowStreamingPolicy,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            chunk_size_m: 128.0,
            active_radius_m: 320.0,
            simulation: None,
            prefetch_radius_m: 520.0,
            proxy_radius_m: 1800.0,
            elevated_horizon: None,
            view_coverage: None,
            representation: None,
            ring_hysteresis_m: 28.0,
            migration_hysteresis_m: 1.0,
            io_workers: 4,
            max_transitions_per_frame: 24,
            max_spawns_per_frame: 2048,
            commit_budget_ms: 1.5,
            lookahead_s: 0.20,
            slow_streaming: SlowStreamingPolicy::default(),
        }
    }
}

/// Streaming health indicator inspired by UE 5.10 `EStreamingPerformance`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum SlowStreamingState {
    #[default]
    Normal,
    /// An `ActiveSim` cell is still unready inside `warning_ratio * active_radius`.
    Warning,
    /// An `ActiveSim` cell is still unready inside `block_ratio * active_radius` (collision risk).
    Blocking,
}

/// Policy governing slow-streaming warning & collision-critical blocking flushes.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlowStreamingPolicy {
    pub warning_ratio: f32,
    pub block_ratio: f32,
    /// When enabled, synchronously completes collision-critical `ActiveSim` cells inside
    /// `block_ratio * active_radius` before returning from `stream_frame_view`.
    pub block_on_collision_miss: bool,
}

impl Default for SlowStreamingPolicy {
    fn default() -> Self {
        Self {
            warning_ratio: 0.50,
            block_ratio: 0.25,
            block_on_collision_miss: false,
        }
    }
}

impl SlowStreamingPolicy {
    /// Strict collision-safe policy: synchronously flushes unready `ActiveSim` cells
    /// before actors can enter missing ground.
    pub fn strict() -> Self {
        Self {
            block_on_collision_miss: true,
            ..Default::default()
        }
    }
}

/// Weighted streaming anchor supporting multi-source priority (`0` = highest, `255` = lowest),
/// optional radius override, and directional sector cones.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StreamingSource {
    pub position: DVec3,
    /// Normalized look direction (`DVec3::ZERO` = omnidirectional).
    pub forward: DVec3,
    /// UE 5.10 priority byte: `0` = highest (`w = 1.0`), `255` = lowest (`w = 0.0`).
    pub priority: u8,
    /// Optional radius override in metres (`0.0` = inherit `StreamingConfig` radii).
    pub radius_override_m: f32,
    /// Directional cone half-angle in radians (`PI` = omnidirectional).
    pub sector_half_angle_rad: f32,
    /// Whether this source activates simulation domains (`ActiveSim`).
    pub activates_simulation: bool,
}

impl Default for StreamingSource {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            forward: DVec3::ZERO,
            priority: 128,
            radius_override_m: 0.0,
            sector_half_angle_rad: std::f32::consts::PI,
            activates_simulation: false,
        }
    }
}

impl StreamingSource {
    /// Normalized priority weight `w_i = 1.0 - priority / 255.0` in `[0.0, 1.0]`.
    #[inline]
    pub fn weight(self) -> f64 {
        1.0 - f64::from(self.priority) / 255.0
    }
}

impl StreamingConfig {
    /// Evaluate once per frame, before both candidate selection and hysteresis.
    /// A rising camera prefetches the next ring. Descending uses the current height.
    pub fn proxy_horizon(&self, sources: StreamSources) -> f32 {
        let Some(h) = self.elevated_horizon else {
            return self.proxy_radius_m;
        };
        let height = sources.view.y.max(sources.predicted.y);
        let rise = (height - h.start_y_m).max(0.);
        (f64::from(self.proxy_radius_m) + rise * f64::from(h.extra_radius_per_m))
            .min(f64::from(h.max_radius_m)) as f32
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(h) = self.elevated_horizon {
            anyhow::ensure!(
                h.start_y_m.is_finite()
                    && h.extra_radius_per_m.is_finite()
                    && h.extra_radius_per_m > 0.
                    && h.max_radius_m.is_finite()
                    && h.max_radius_m >= self.proxy_radius_m,
                "invalid elevated proxy horizon"
            );
        }
        if let Some(coverage) = self.view_coverage {
            coverage.validate(self)?;
        }
        self.ranges().validate()?;
        if let Some(c) = self.representation {
            c.validate()?;
        }
        let radii = [
            self.active_radius_m,
            self.prefetch_radius_m,
            self.proxy_radius_m,
        ];
        anyhow::ensure!(
            self.chunk_size_m.is_finite() && self.chunk_size_m > 0.0,
            "chunk size must be positive"
        );
        anyhow::ensure!(
            radii.iter().all(|r| r.is_finite() && *r >= 0.0)
                && self.prefetch_radius_m <= self.proxy_radius_m
                && (self.simulation.is_some() || self.active_radius_m <= self.prefetch_radius_m),
            "expected nonnegative radii, prefetch <= proxy and default active <= prefetch"
        );
        anyhow::ensure!(
            [self.ring_hysteresis_m, self.migration_hysteresis_m]
                .into_iter()
                .all(|h| h.is_finite() && h >= 0.0),
            "streaming hysteresis must be nonnegative"
        );
        anyhow::ensure!(
            (1..=32).contains(&self.io_workers)
                && self.max_transitions_per_frame > 0
                && self.max_spawns_per_frame > 0
                && self.commit_budget_ms.is_finite()
                && self.commit_budget_ms > 0.
                && self.lookahead_s.is_finite()
                && self.lookahead_s >= 0.,
            "invalid streaming budget"
        );
        anyhow::ensure!(
            self.slow_streaming.warning_ratio.is_finite()
                && self.slow_streaming.block_ratio.is_finite()
                && self.slow_streaming.block_ratio >= 0.0
                && self.slow_streaming.block_ratio <= self.slow_streaming.warning_ratio
                && self.slow_streaming.warning_ratio <= 1.0,
            "invalid slow_streaming policy ratios"
        );
        Ok(())
    }
}

/// Authored / cooked contents for a single spatial chunk (separate far proxies vs full detail entities).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChunkBlueprint {
    pub coord: IVec3,
    /// Static visuals shared across all resident levels. Loaded once per visit.
    #[serde(default)]
    pub shared_entities: Vec<EntitySpawnDesc>,
    pub proxy_entities: Vec<EntitySpawnDesc>,
    pub detail_entities: Vec<EntitySpawnDesc>,
    /// Optional `.wcell` v3 zero-entity static visual & static collision batch (`FastGeoPage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_geo: Option<Arc<crate::FastGeoPage>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamingStats {
    pub proxy_horizon_m: f32,
    pub active_chunks: u32,
    pub physics_chunks: u32,
    pub animation_chunks: u32,
    pub mover_chunks: u32,
    pub ai_chunks: u32,
    pub dormant_chunks: u32,
    pub proxy_chunks: u32,
    pub unloaded_blueprints: u32,
    pub total_entities: u32,
    pub migrations_this_frame: u32,
    pub chunks_loaded_this_frame: u32,
    pub chunks_unloaded_this_frame: u32,
    pub deferred_transitions: u32,
    pub committed_entities: u32,
    pub prepared_chunks: u32,
    pub staged_entities: u32,
    pub pending_builds: u32,
    pub pending_reads: u32,
    pub fast_geo_pages: u32,
    pub fast_geo_instances: u32,
    pub fast_geo_colliders: u32,
    pub slow_streaming_state: SlowStreamingState,
    pub blocking_flushes: u32,
}

/// Simulation drives physics. View and predicted view only request render content.
#[derive(Clone, Copy)]
pub struct StreamSources {
    pub simulation: DVec3,
    pub view: DVec3,
    pub predicted: DVec3,
}

impl StreamSources {
    pub fn camera(view: DVec3) -> Self {
        Self {
            simulation: view,
            view,
            predicted: view,
        }
    }
}

use anyhow::{Context, Result, ensure};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug)]
pub enum ChunkSource {
    Memory(Arc<ChunkBlueprint>),
    File(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CellCounts {
    pub overlay: usize,
    pub shared: usize,
}
impl CellCounts {
    pub fn total(self) -> usize {
        self.overlay + self.shared
    }
}
#[derive(Default)]
pub(crate) struct CellRows {
    pub overlay: Vec<EntitySpawnDesc>,
    pub shared: Vec<EntitySpawnDesc>,
    pub fast_geo: Option<Arc<crate::FastGeoPage>>,
}
impl CellRows {
    pub fn counts(&self) -> CellCounts {
        CellCounts {
            overlay: self.overlay.len(),
            shared: self.shared.len(),
        }
    }
    pub fn into_rows(mut self) -> Vec<EntitySpawnDesc> {
        if self.overlay.is_empty() {
            return self.shared;
        }
        self.overlay.append(&mut self.shared);
        self.overlay
    }
}

impl ChunkSource {
    pub fn blueprint(&self, coord: IVec3) -> Result<ChunkBlueprint> {
        let rows = self.read_on(coord, true, true, None)?;
        Ok(ChunkBlueprint {
            coord,
            shared_entities: rows.shared,
            detail_entities: rows.overlay,
            proxy_entities: self.read_on(coord, false, false, None)?.overlay,
            fast_geo: rows.fast_geo,
        })
    }
    pub(crate) fn read_on(
        &self,
        coord: IVec3,
        detail: bool,
        cold: bool,
        ctx: Option<&mut engine_jobs::io::IoContext<'_>>,
    ) -> Result<CellRows> {
        let rows = match self {
            Self::Memory(bp) => CellRows {
                overlay: if detail {
                    bp.detail_entities.clone()
                } else {
                    bp.proxy_entities.clone()
                },
                shared: if cold {
                    bp.shared_entities.clone()
                } else {
                    Vec::new()
                },
                fast_geo: if cold { bp.fast_geo.clone() } else { None },
            },
            Self::File(path) => cell::read(path, coord, detail, cold, ctx)
                .with_context(|| format!("loading {} ({coord:?})", path.display()))?,
        };
        validate_rows(coord, &rows.overlay)?;
        validate_shared(coord, &rows.shared)?;
        if let Some(ref fg) = rows.fast_geo {
            ensure!(fg.coord == coord, "FastGeoPage coordinate mismatch");
            fg.validate()?;
        }
        Ok(rows)
    }
}

impl EntitySpawnDesc {
    /// Shared visuals can use geometry LOD and the procedural wind palette.
    /// A static collider can share the same identity. Its physical body is
    /// activated by the physics and Mover query ranges.
    pub fn can_share_visual(&self) -> bool {
        use engine_core::EntityTags as T;
        let collision = T::STATIC_COLLIDER | T::PHYSICS_CAPABLE;
        let static_shape = if self.physics_proxy.is_valid() {
            self.tags.contains(collision)
        } else {
            !self.tags.intersects(collision)
        };
        static_shape
            && !self.tags.intersects(
                T::MOVABLE
                    | T::DYNAMIC_BODY
                    | T::KINEMATIC
                    | T::PHYSICS_ACTIVE
                    | T::MOVER_ENABLED
                    | T::HAS_SKELETON
                    | T::UAF_ACTIVE
                    | T::PROXY_LAYER
                    | T::PERSISTENT
                    | T::LIGHT,
            )
            && !self.skeleton.is_valid()
            && self.light.is_none()
    }
}
fn validate_shared(coord: IVec3, rows: &[EntitySpawnDesc]) -> Result<()> {
    validate_rows(coord, rows)?;
    ensure!(
        rows.iter().all(EntitySpawnDesc::can_share_visual),
        "shared layers require static visual content in {coord:?}"
    );
    Ok(())
}
fn validate_rows(coord: IVec3, rows: &[EntitySpawnDesc]) -> Result<()> {
    for row in rows {
        ensure!(
            row.world_position.is_finite()
                && row.rotation.is_normalized()
                && row.scale.is_finite()
                && row.bounds_radius.is_finite()
                && !row.tags.contains(engine_core::EntityTags::PERSISTENT)
                && !row.light.as_ref().is_some_and(|l| l.kind.is_infinite()),
            "invalid spatial entity in {coord:?}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altitude_expands_only_proxy_demand_and_preserves_hysteresis() -> Result<()> {
        let mut cfg = StreamingConfig {
            chunk_size_m: 32.,
            active_radius_m: 50.,
            prefetch_radius_m: 110.,
            proxy_radius_m: 160.,
            ring_hysteresis_m: 5.,
            elevated_horizon: Some(ElevatedHorizon {
                start_y_m: 510.,
                extra_radius_per_m: 2.,
                max_radius_m: 280.,
            }),
            ..Default::default()
        };
        cfg.validate()?;
        let ground = StreamSources::camera(DVec3::Y * 500.);
        let climbing = StreamSources {
            predicted: DVec3::Y * 540.,
            ..ground
        };
        assert_eq!(cfg.proxy_horizon(ground), 160.);
        assert_eq!(cfg.proxy_horizon(climbing), 220.);
        assert_eq!(
            cfg.proxy_horizon(StreamSources::camera(DVec3::Y * 99999.)),
            280.
        );
        let mut world = crate::World::new(cfg, 2)?;
        // More than 4096 sparse cells forces the indexed visit path.
        for i in 0..4200 {
            world.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::X * i,
                ..Default::default()
            });
        }
        let a = world.stream_sync(ground)?;
        let b = world.stream_sync(climbing)?;
        assert_eq!(b.proxy_chunks, a.proxy_chunks + 2);
        assert_eq!(
            (b.active_chunks, b.dormant_chunks),
            (a.active_chunks, a.dormant_chunks)
        );
        let descend = |y| StreamSources::camera(DVec3::Y * y);
        assert_eq!(
            world.stream_sync(descend(533.))?.proxy_chunks,
            b.proxy_chunks
        );
        assert_eq!(
            world.stream_sync(descend(531.))?.proxy_chunks,
            b.proxy_chunks - 1
        );
        assert_eq!(world.stream_sync(ground)?.proxy_chunks, a.proxy_chunks);
        cfg.elevated_horizon.as_mut().unwrap().max_radius_m = 90.;
        assert!(cfg.validate().is_err());
        Ok(())
    }

    #[test]
    fn slow_streaming_guard_detects_warning_and_flushes_blocking_collision_cells() -> Result<()> {
        let mut cfg = StreamingConfig {
            chunk_size_m: 64.0,
            active_radius_m: 128.0,
            prefetch_radius_m: 256.0,
            proxy_radius_m: 512.0,
            max_transitions_per_frame: 1,
            max_spawns_per_frame: 2,
            slow_streaming: SlowStreamingPolicy::default(),
            ..Default::default()
        };
        let mut w = crate::World::new(cfg, 2)?;
        w.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            detail_entities: vec![
                EntitySpawnDesc {
                    tags: engine_core::EntityTags::STATIC_COLLIDER
                        | engine_core::EntityTags::PHYSICS_CAPABLE,
                    ..Default::default()
                };
                8
            ],
            ..Default::default()
        });

        // Non-blocking default policy detects Blocking state while cell is unready on frame 1.
        let stats = w.stream_frame(StreamSources::camera(DVec3::new(32.0, 0.0, 32.0)))?;
        assert_eq!(stats.slow_streaming_state, SlowStreamingState::Blocking);
        assert_eq!(stats.blocking_flushes, 0);
        assert_eq!(stats.active_chunks, 0);

        // Enabling strict collision-miss guard synchronously flushes the cell so ground is guaranteed!
        cfg.slow_streaming = SlowStreamingPolicy::strict();
        w.set_slow_streaming_policy(cfg.slow_streaming)?;
        let flushed = w.stream_frame(StreamSources::camera(DVec3::new(32.0, 0.0, 32.0)))?;
        assert_eq!(flushed.slow_streaming_state, SlowStreamingState::Blocking);
        assert_eq!(flushed.blocking_flushes, 1);
        assert_eq!(flushed.active_chunks, 1);
        assert_eq!(flushed.total_entities, 8);
        Ok(())
    }

    #[test]
    fn weighted_streaming_sources_drive_multi_anchor_residency_and_priority() -> Result<()> {
        let mut w = crate::World::new(StreamingConfig::default(), 2)?;
        for x in [0, 20, -20] {
            w.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::X * x,
                detail_entities: vec![EntitySpawnDesc::default()],
                ..Default::default()
            });
        }
        w.set_streaming_sources(&[
            StreamingSource {
                position: DVec3::new(20.0 * 128.0 + 64.0, 0.0, 64.0),
                forward: DVec3::X,
                priority: 0,
                radius_override_m: 160.0,
                sector_half_angle_rad: std::f32::consts::PI,
                activates_simulation: true,
            },
            StreamingSource {
                position: DVec3::new(-20.0 * 128.0 + 64.0, 0.0, 64.0),
                forward: -DVec3::X,
                priority: 240,
                radius_override_m: 160.0,
                sector_half_angle_rad: std::f32::consts::PI,
                activates_simulation: false,
            },
        ])?;

        let stats = w.stream_sync(StreamSources::camera(DVec3::Z * 10000.0))?;
        assert_eq!(stats.active_chunks, 1);
        assert_eq!(stats.dormant_chunks, 1);
        assert_eq!(
            w.chunk(IVec3::X * 20).unwrap().residency,
            ChunkResidency::ActiveSim
        );
        assert_eq!(
            w.chunk(IVec3::X * -20).unwrap().residency,
            ChunkResidency::LoadedDormant
        );
        assert!(w.chunk(IVec3::ZERO).is_none());
        Ok(())
    }
}
