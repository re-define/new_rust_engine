//! UE 5.10 / 6.0-aligned 3-State World Partition Streaming (`Unloaded / Loaded / Activated`).
//!
//! World Partition exclusively manages spatial cell residency (default 128 m cell grid),
//! asynchronous I/O + staging (`Loaded`), O(1) world activation (`Activated`), and HLOD
//! distant representation selection. Simulation module activation (Physics, UAF Animation,
//! Mover, AI) is completely decoupled and owned independently by each module.

mod activation;
pub use activation::{ActivationBand, SimulationDomain, SystemActivity};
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

/// Spatial chunk ownership for both scene authoring and live migration (2D horizontal default).
pub fn chunk_coord(position: DVec3, chunk_size_m: f32) -> IVec3 {
    chunk_coord_3d(position, chunk_size_m, None)
}

/// Spatial chunk ownership supporting optional 3D vertical partitioning when `chunk_height_m` is `Some`.
pub fn chunk_coord_3d(position: DVec3, chunk_size_m: f32, chunk_height_m: Option<f32>) -> IVec3 {
    let size = f64::from(chunk_size_m);
    let y = chunk_height_m.map_or(0, |h| (position.y / f64::from(h)).floor() as i32);
    IVec3::new(
        (position.x / size).floor() as i32,
        y,
        (position.z / size).floor() as i32,
    )
}

/// Three-state World Partition cell residency matching UE `EWorldPartitionRuntimeCellState`.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum ChunkResidency {
    /// Cell exists only as blueprint/disk archive; zero arena blocks resident.
    #[default]
    Unloaded = 0,
    /// Cell data is asynchronously loaded and staged in memory (preload ring / `Loaded` source),
    /// hidden from rendering, lights, FastGeo, and simulation until promoted to `Activated`.
    Loaded = 1,
    /// Cell is live in the world: visible to rendering, FastGeo mounted, and eligible for
    /// independent simulation activation owned by Physics, UAF Animation, Mover, and AI modules.
    Activated = 2,
}

/// Optional altitude-driven HLOD horizon expansion (in the same world-space height datum).
/// Only HLOD visibility expands on climb; detail cell `loading_range_m` never inflates.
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
    /// Horizontal World Partition cell size in metres (default `128.0`, matching UE `12800 cm`).
    pub chunk_size_m: f32,
    /// Optional vertical cell height in metres for true 3D multi-story/cave/orbital partitioning.
    /// `None` (default) uses a flat 2D horizontal grid (`coord.y == 0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_height_m: Option<f32>,
    /// Cell activation radius (`Activated` state) in metres (default `256.0`, matching UE `25600 cm`).
    pub loading_range_m: f32,
    /// Outer asynchronous preload margin beyond `loading_range_m` (`Loaded` staging band; default `128.0`).
    pub preload_margin_m: f32,
    /// Distant HLOD visibility horizon in metres (default `1024.0`; managed by HLOD representation).
    pub hlod_horizon_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated_horizon: Option<ElevatedHorizon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_coverage: Option<ViewCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub representation: Option<crate::RepresentationConfig>,
    pub ring_hysteresis_m: f32,
    pub migration_hysteresis_m: f32,
    /// UE `wp.Runtime.UpdateStreaming.LocationQuantization` (default `4.0` m = 400 cm).
    pub location_quantization_m: f32,
    /// UE `wp.Runtime.UpdateStreaming.RotationQuantization` (default `10.0` degrees).
    pub rotation_quantization_deg: f32,
    /// Worker count shared by world cells, HLOD archives, and geometry pages.
    pub io_workers: usize,
    /// Bound per-frame state transitions and staged entity construction independently.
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
            chunk_height_m: None,
            loading_range_m: 256.0,
            preload_margin_m: 128.0,
            hlod_horizon_m: 1024.0,
            elevated_horizon: None,
            view_coverage: None,
            representation: None,
            ring_hysteresis_m: 32.0,
            migration_hysteresis_m: 1.0,
            location_quantization_m: 4.0,
            rotation_quantization_deg: 10.0,
            io_workers: 4,
            max_transitions_per_frame: 24,
            max_spawns_per_frame: 2048,
            commit_budget_ms: 1.5,
            lookahead_s: 0.25,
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
    /// An `Activated` cell is still unready inside `warning_ratio * loading_range_m`.
    Warning,
    /// An `Activated` cell is still unready inside `block_ratio * loading_range_m` (collision risk).
    Blocking,
}

/// Policy governing slow-streaming warning & collision-critical blocking flushes.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlowStreamingPolicy {
    pub warning_ratio: f32,
    pub block_ratio: f32,
    /// When enabled, synchronously completes unready `Activated` cells inside
    /// `block_ratio * loading_range_m` before returning from `stream_frame_view`.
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
    /// Strict collision-safe policy: synchronously flushes unready `Activated` cells
    /// before actors can enter missing ground.
    pub fn strict() -> Self {
        Self {
            block_on_collision_miss: true,
            ..Default::default()
        }
    }
}

/// Weighted streaming anchor matching UE `FWorldPartitionStreamingSource`
/// (priority `0` = highest .. `255` = lowest, optional radius override, sector cone,
/// and target cell state `Loaded` vs `Activated`).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StreamingSource {
    pub position: DVec3,
    /// Normalized look direction (`DVec3::ZERO` = omnidirectional).
    pub forward: DVec3,
    /// UE 5.10 priority byte: `0` = highest (`w = 1.0`), `255` = lowest (`w = 0.0`).
    pub priority: u8,
    /// Optional radius override in metres (`0.0` = inherit `StreamingConfig::loading_range_m`).
    pub radius_override_m: f32,
    /// Directional cone half-angle in radians (`PI` = omnidirectional).
    pub sector_half_angle_rad: f32,
    /// Target state requested by this anchor (`Activated` or preload-only `Loaded`).
    pub target_state: ChunkResidency,
}

impl Default for StreamingSource {
    fn default() -> Self {
        Self {
            position: DVec3::ZERO,
            forward: DVec3::ZERO,
            priority: 128,
            radius_override_m: 0.0,
            sector_half_angle_rad: std::f32::consts::PI,
            target_state: ChunkResidency::Activated,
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
    /// Compute the owning cell coordinate for `position` under this config's 2D or 3D grid.
    #[inline]
    pub fn chunk_coord(&self, position: DVec3) -> IVec3 {
        chunk_coord_3d(position, self.chunk_size_m, self.chunk_height_m)
    }

    /// Compute the world-space origin of cell `coord` under this config's 2D or 3D grid.
    #[inline]
    pub fn chunk_origin(&self, coord: IVec3) -> DVec3 {
        let s = f64::from(self.chunk_size_m);
        let y = self
            .chunk_height_m
            .map_or(0.0, |h| f64::from(coord.y) * f64::from(h));
        DVec3::new(f64::from(coord.x) * s, y, f64::from(coord.z) * s)
    }

    /// Outer radius of the `Loaded` asynchronous preload band (`loading_range_m + preload_margin_m`).
    #[inline]
    pub fn preload_radius_m(&self) -> f32 {
        self.loading_range_m + self.preload_margin_m
    }

    /// Evaluate once per frame, before both HLOD selection and hysteresis.
    /// A rising camera extends the distant HLOD horizon; descending uses current height.
    pub fn hlod_horizon(&self, sources: StreamSources) -> f32 {
        let Some(h) = self.elevated_horizon else {
            return self.hlod_horizon_m;
        };
        let height = sources.view.y.max(sources.predicted.y);
        let rise = (height - h.start_y_m).max(0.);
        (f64::from(self.hlod_horizon_m) + rise * f64::from(h.extra_radius_per_m))
            .min(f64::from(h.max_radius_m)) as f32
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(h) = self.elevated_horizon {
            anyhow::ensure!(
                h.start_y_m.is_finite()
                    && h.extra_radius_per_m.is_finite()
                    && h.extra_radius_per_m > 0.
                    && h.max_radius_m.is_finite()
                    && h.max_radius_m >= self.hlod_horizon_m,
                "invalid elevated HLOD horizon"
            );
        }
        if let Some(coverage) = self.view_coverage {
            coverage.validate(self)?;
        }
        if let Some(c) = self.representation {
            c.validate()?;
        }
        anyhow::ensure!(
            self.chunk_size_m.is_finite() && self.chunk_size_m > 0.0,
            "chunk size must be positive"
        );
        if let Some(h) = self.chunk_height_m {
            anyhow::ensure!(h.is_finite() && h > 0.0, "chunk height must be positive");
        }
        let radii = [
            self.loading_range_m,
            self.preload_margin_m,
            self.hlod_horizon_m,
        ];
        anyhow::ensure!(
            radii.iter().all(|r| r.is_finite() && *r >= 0.0)
                && self.loading_range_m <= self.hlod_horizon_m,
            "expected nonnegative radii and loading_range_m <= hlod_horizon_m"
        );
        anyhow::ensure!(
            [
                self.ring_hysteresis_m,
                self.migration_hysteresis_m,
                self.location_quantization_m,
                self.rotation_quantization_deg,
            ]
            .into_iter()
            .all(|h| h.is_finite() && h >= 0.0),
            "streaming hysteresis and quantization must be nonnegative"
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

/// Authored / cooked contents for a single 128 m spatial cell.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChunkBlueprint {
    pub coord: IVec3,
    /// Static visuals/colliders shared across residency transitions.
    #[serde(default)]
    pub shared_entities: Vec<EntitySpawnDesc>,
    /// Retained for `.wcell` v1–v3 schema backward compatibility; distant visuals use HLOD.
    #[serde(default)]
    pub proxy_entities: Vec<EntitySpawnDesc>,
    /// Cell-local dynamic/scripted/light/actor entities resident while `Loaded`/`Activated`.
    #[serde(default)]
    pub detail_entities: Vec<EntitySpawnDesc>,
    /// Optional zero-entity static visual & static collision batch (`FastGeoPage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_geo: Option<Arc<crate::FastGeoPage>>,
    /// Optional world-space content AABB `[min, max]` for UE `URuntimePartitionLHGrid`
    /// loose-hierarchical cell promotion (oversized landmarks exceeding `1.25 * chunk_size_m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_bounds: Option<[DVec3; 2]>,
}

/// Pure 3-state World Partition + FastGeo + HLOD telemetry (decoupled from simulation modules).
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamingStats {
    pub hlod_horizon_m: f32,
    pub activated_chunks: u32,
    pub loaded_chunks: u32,
    pub unloaded_blueprints: u32,
    pub skipped_updates: u32,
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
    pub fast_geo_clusters: u32,
    pub hlod_visible_pages: u32,
    pub hlod_prewarm_pages: u32,
    pub hlod_warmup_held: u32,
    pub slow_streaming_state: SlowStreamingState,
    pub blocking_flushes: u32,
}

/// Primary camera & authority anchor for 3-state World Partition streaming.
#[derive(Clone, Copy)]
pub struct StreamSources {
    pub authority: DVec3,
    pub view: DVec3,
    pub predicted: DVec3,
}

impl StreamSources {
    pub fn camera(view: DVec3) -> Self {
        Self {
            authority: view,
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
    pub detail: usize,
    pub shared: usize,
}
impl CellCounts {
    pub fn total(self) -> usize {
        self.detail + self.shared
    }
}

#[derive(Default)]
pub(crate) struct CellRows {
    pub detail: Vec<EntitySpawnDesc>,
    pub shared: Vec<EntitySpawnDesc>,
    pub fast_geo: Option<Arc<crate::FastGeoPage>>,
}
impl CellRows {
    pub fn counts(&self) -> CellCounts {
        CellCounts {
            detail: self.detail.len(),
            shared: self.shared.len(),
        }
    }
    pub fn into_rows(mut self) -> Vec<EntitySpawnDesc> {
        if self.detail.is_empty() {
            return self.shared;
        }
        self.detail.append(&mut self.shared);
        self.detail
    }
}

impl ChunkSource {
    pub fn content_bounds(&self) -> Option<[DVec3; 2]> {
        match self {
            Self::Memory(bp) => bp.content_bounds,
            Self::File(_) => None,
        }
    }

    pub fn blueprint(&self, coord: IVec3) -> Result<ChunkBlueprint> {
        let rows = self.read_on(coord, None)?;
        Ok(ChunkBlueprint {
            coord,
            shared_entities: rows.shared,
            detail_entities: rows.detail,
            proxy_entities: Vec::new(),
            fast_geo: rows.fast_geo,
            content_bounds: self.content_bounds(),
        })
    }

    pub(crate) fn read_on(
        &self,
        coord: IVec3,
        ctx: Option<&mut engine_jobs::io::IoContext<'_>>,
    ) -> Result<CellRows> {
        let rows = match self {
            Self::Memory(bp) => CellRows {
                detail: bp.detail_entities.clone(),
                shared: bp.shared_entities.clone(),
                fast_geo: bp.fast_geo.clone(),
            },
            Self::File(path) => cell::read(path, coord, ctx)
                .with_context(|| format!("loading {} ({coord:?})", path.display()))?,
        };
        validate_rows(coord, &rows.detail)?;
        validate_shared(coord, &rows.shared)?;
        if let Some(ref fg) = rows.fast_geo {
            ensure!(fg.coord == coord, "FastGeoPage coordinate mismatch");
            fg.validate()?;
        }
        Ok(rows)
    }
}

impl EntitySpawnDesc {
    /// Static visual/collider rows eligible for `FastGeo` zero-entity packing or shared cell layers.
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
    fn altitude_expands_only_hlod_horizon_not_cell_residency() -> Result<()> {
        let mut cfg = StreamingConfig {
            chunk_size_m: 128.0,
            loading_range_m: 128.0,
            preload_margin_m: 64.0,
            hlod_horizon_m: 384.0,
            ring_hysteresis_m: 16.0,
            elevated_horizon: Some(ElevatedHorizon {
                start_y_m: 500.0,
                extra_radius_per_m: 4.0,
                max_radius_m: 900.0,
            }),
            ..Default::default()
        };
        cfg.validate()?;
        let ground = StreamSources::camera(DVec3::Y * 500.0);
        let climbing = StreamSources {
            predicted: DVec3::Y * 540.0,
            ..ground
        };
        assert_eq!(cfg.hlod_horizon(ground), 384.0);
        assert_eq!(cfg.hlod_horizon(climbing), 544.0);
        assert_eq!(
            cfg.hlod_horizon(StreamSources::camera(DVec3::Y * 99999.0)),
            900.0
        );
        let mut world = crate::World::new(cfg, 2)?;
        for i in 0..16 {
            world.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::X * i,
                ..Default::default()
            });
        }
        let a = world.stream_sync(ground)?;
        let b = world.stream_sync(climbing)?;
        assert_eq!(
            (b.activated_chunks, b.loaded_chunks),
            (a.activated_chunks, a.loaded_chunks)
        );
        assert!(b.hlod_horizon_m > a.hlod_horizon_m);
        cfg.elevated_horizon.as_mut().unwrap().max_radius_m = 200.0;
        assert!(cfg.validate().is_err());
        Ok(())
    }

    #[test]
    fn slow_streaming_guard_detects_warning_and_flushes_blocking_collision_cells() -> Result<()> {
        let mut cfg = StreamingConfig {
            chunk_size_m: 128.0,
            loading_range_m: 256.0,
            preload_margin_m: 128.0,
            hlod_horizon_m: 768.0,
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

        let stats = w.stream_frame(StreamSources::camera(DVec3::new(64.0, 0.0, 64.0)))?;
        assert_eq!(stats.slow_streaming_state, SlowStreamingState::Blocking);
        assert_eq!(stats.blocking_flushes, 0);
        assert_eq!(stats.activated_chunks, 0);

        cfg.slow_streaming = SlowStreamingPolicy::strict();
        w.set_slow_streaming_policy(cfg.slow_streaming)?;
        let flushed = w.stream_frame(StreamSources::camera(DVec3::new(64.0, 0.0, 64.0)))?;
        assert_eq!(flushed.slow_streaming_state, SlowStreamingState::Blocking);
        assert_eq!(flushed.blocking_flushes, 1);
        assert_eq!(flushed.activated_chunks, 1);
        assert_eq!(flushed.total_entities, 8);
        Ok(())
    }

    #[test]
    fn weighted_streaming_sources_drive_three_state_residency_and_priority() -> Result<()> {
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
                target_state: ChunkResidency::Activated,
            },
            StreamingSource {
                position: DVec3::new(-20.0 * 128.0 + 64.0, 0.0, 64.0),
                forward: -DVec3::X,
                priority: 240,
                radius_override_m: 160.0,
                sector_half_angle_rad: std::f32::consts::PI,
                target_state: ChunkResidency::Loaded,
            },
        ])?;

        let stats = w.stream_sync(StreamSources::camera(DVec3::Z * 10000.0))?;
        assert_eq!(stats.activated_chunks, 1);
        assert_eq!(stats.loaded_chunks, 1);
        assert_eq!(
            w.chunk(IVec3::X * 20).unwrap().residency,
            ChunkResidency::Activated
        );
        assert_eq!(
            w.chunk(IVec3::X * -20).unwrap().residency,
            ChunkResidency::Loaded
        );
        assert!(w.chunk(IVec3::ZERO).is_none());
        Ok(())
    }

    #[test]
    fn vertical_3d_streaming_isolates_stacked_floors_by_altitude() -> Result<()> {
        let cfg = StreamingConfig {
            chunk_size_m: 128.0,
            chunk_height_m: Some(32.0),
            loading_range_m: 40.0,
            preload_margin_m: 32.0,
            hlod_horizon_m: 256.0,
            ring_hysteresis_m: 4.0,
            ..Default::default()
        };
        let mut w = crate::World::new(cfg, 2)?;
        assert_eq!(
            w.chunk_coord_for_pos(DVec3::new(10.0, 70.0, 10.0)),
            IVec3::new(0, 2, 0)
        );
        assert_eq!(
            w.chunk_origin(IVec3::new(0, 2, 0)),
            DVec3::new(0.0, 64.0, 0.0)
        );
        for floor in [0, 2, 8] {
            w.register_chunk_blueprint(ChunkBlueprint {
                coord: IVec3::new(0, floor, 0),
                detail_entities: vec![EntitySpawnDesc {
                    world_position: DVec3::new(64.0, floor as f64 * 32.0 + 16.0, 64.0),
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        // Camera on ground floor (y = 16 m): floor 0 Activated, floor 2 Loaded, floor 8 Unloaded!
        let stats = w.stream_sync(StreamSources::camera(DVec3::new(64.0, 16.0, 64.0)))?;
        assert_eq!(stats.activated_chunks, 1);
        assert_eq!(stats.loaded_chunks, 1);
        assert_eq!(
            w.chunk(IVec3::new(0, 0, 0)).unwrap().residency,
            ChunkResidency::Activated
        );
        assert_eq!(
            w.chunk(IVec3::new(0, 2, 0)).unwrap().residency,
            ChunkResidency::Loaded
        );
        assert!(w.chunk(IVec3::new(0, 8, 0)).is_none());

        // Sparse hierarchical GameplayTag test (zero archetype migration):
        let e = w.spawn(EntitySpawnDesc::default())?;
        w.add_gameplay_tag(e, "Faction.Merchant.Caravan");
        assert!(w.has_gameplay_tag(e, "Faction"));
        assert!(w.has_gameplay_tag(e, "Faction.Merchant"));
        assert!(!w.has_gameplay_tag(e, "Faction.Guard"));
        assert!(w.remove_gameplay_tag(e, "Faction.Merchant.Caravan"));
        assert!(!w.has_gameplay_tag(e, "Faction"));
        Ok(())
    }
}
