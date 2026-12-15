//! 4-state CPU World Partition streaming (`Unloaded -> ProxyOnly -> LoadedDormant -> ActiveSim`).
//! Distant chunks only instantiate lightweight HLOD/CLOD root proxies (zero physics/animation cost);
//! near chunks activate full Mover, UAF animation, and Rapier3D physics.

mod cell;
mod queue;
use crate::world::EntitySpawnDesc;
use glam::{DVec3, IVec3};
pub(crate) use queue::StreamQueue;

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
    /// Far streaming ring: only HLOD / CLOD root proxies loaded; zero physics/animation.
    ProxyOnly = 1,
    /// Mid prefetch ring: full entities staged in pre-allocated 64 KiB blocks, dormant.
    LoadedDormant = 2,
    /// Near active ring: full simulation (`PHYSICS_ACTIVE | UAF_ACTIVE | MOVER_ENABLED`).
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
    pub active_radius_m: f32,
    pub prefetch_radius_m: f32,
    pub proxy_radius_m: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated_horizon: Option<ElevatedHorizon>,
    pub ring_hysteresis_m: f32,
    pub migration_hysteresis_m: f32,
    /// Concurrent file reads and layer decoders per world.
    pub io_workers: usize,
    /// Bound transitions and hidden entity construction independently.
    pub max_transitions_per_frame: usize,
    pub max_spawns_per_frame: usize,
    pub commit_budget_ms: f32,
    pub lookahead_s: f32,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            // Large 128m × 128m spatial partition chunks (4× footprint vs 64m)
            chunk_size_m: 128.0,
            // Enlarged active simulation ring: full Rapier3D physics + UAF animation + Mover within 320m
            active_radius_m: 320.0,
            // Full high-precision `.clod` detail retained out to 520m; downgrades to HLOD Proxy only beyond 520m
            prefetch_radius_m: 520.0,
            // Horizon-covering 1.8 km HLOD proxy ring so distant landmasses are always resident & lit
            proxy_radius_m: 1800.0,
            elevated_horizon: None,
            ring_hysteresis_m: 28.0,
            migration_hysteresis_m: 1.0,
            io_workers: 4,
            max_transitions_per_frame: 24,
            max_spawns_per_frame: 2048,
            commit_budget_ms: 1.5,
            lookahead_s: 0.20,
        }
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

    /// The same horizontal activation band applies to cell centers and mobile actors.
    pub fn simulation_active(&self, position: DVec3, origin: DVec3, was_active: bool) -> bool {
        let radius = self.active_radius_m
            + if was_active {
                self.ring_hysteresis_m
            } else {
                0.
            };
        let d = position - origin;
        d.x * d.x + d.z * d.z <= f64::from(radius).powi(2)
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
                && radii.windows(2).all(|w| w[0] <= w[1]),
            "expected 0 <= active <= prefetch <= proxy"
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamingStats {
    pub proxy_horizon_m: f32,
    pub active_chunks: u32,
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

    pub(crate) fn target_with(
        &self,
        center: DVec3,
        current: ChunkResidency,
        cfg: &StreamingConfig,
        extra: &[DVec3],
    ) -> (ChunkResidency, f64) {
        use ChunkResidency::*;
        let distance = |p: DVec3| (p.x - center.x).powi(2) + (p.z - center.z).powi(2);
        let nearest = extra.iter().copied().fold(self.simulation, |best, p| {
            if distance(p) < distance(best) {
                p
            } else {
                best
            }
        });
        if cfg.simulation_active(center, nearest, current == ActiveSim) {
            return (ActiveSim, distance(nearest));
        }
        let view = distance(self.view).min(distance(self.predicted));
        let within = |level, r: f32, d: f64| {
            let h = if current >= level {
                cfg.ring_hysteresis_m
            } else {
                0.0
            };
            d <= f64::from(r + h).powi(2)
        };
        if within(LoadedDormant, cfg.prefetch_radius_m, view) {
            (LoadedDormant, view)
        } else if within(ProxyOnly, cfg.proxy_radius_m, view) {
            (ProxyOnly, view)
        } else {
            (Unloaded, view)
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
pub(crate) struct CellRows {
    pub overlay: Vec<EntitySpawnDesc>,
    pub shared: Vec<EntitySpawnDesc>,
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
            },
            Self::File(path) => cell::read(path, coord, detail, cold, ctx)
                .with_context(|| format!("loading {} ({coord:?})", path.display()))?,
        };
        validate_rows(coord, &rows.overlay)?;
        validate_shared(coord, &rows.shared)?;
        Ok(rows)
    }
}

impl EntitySpawnDesc {
    /// Shared visuals can use geometry LOD and the procedural wind palette.
    /// A static collider can share the same identity. Its physical body is
    /// created only on entry to ActiveSim, just like a detail-only collider.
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
                    | T::HLOD_PROXY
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

/// Sorted Z/X rows bound the work to the source rectangles and
/// already resident cells. A teleport must still visit the old working set.
#[derive(Default)]
pub(crate) struct StreamIndex {
    cells: Vec<(IVec3, ChunkResidency)>,
    dirty: bool,
    resident: std::collections::BTreeSet<usize>,
    candidates: Vec<usize>,
}
impl StreamIndex {
    pub fn add(&mut self, coord: IVec3) {
        self.cells.push((coord, ChunkResidency::Unloaded));
        self.dirty = true;
    }
    pub fn reset(&mut self, coord: IVec3) {
        if let Some(i) = self
            .resident
            .iter()
            .copied()
            .find(|&i| self.cells[i].0 == coord)
        {
            self.set(i, ChunkResidency::Unloaded);
        }
    }
    pub fn set(&mut self, i: usize, state: ChunkResidency) {
        self.cells[i].1 = state;
        if state == ChunkResidency::Unloaded {
            self.resident.remove(&i);
        } else {
            self.resident.insert(i);
        }
    }
    pub fn unloaded(&self) -> u32 {
        (self.cells.len() - self.resident.len()) as u32
    }
    pub fn visit(
        &mut self,
        cfg: &StreamingConfig,
        sources: StreamSources,
        extra: &[DVec3],
        mut visit: impl FnMut(usize, IVec3, ChunkResidency),
    ) {
        if self.dirty {
            self.cells.sort_unstable_by_key(|(p, _)| (p.z, p.x, p.y));
            self.resident = self
                .cells
                .iter()
                .enumerate()
                .filter_map(|(i, (_, s))| (*s != ChunkResidency::Unloaded).then_some(i))
                .collect();
            self.dirty = false;
        }
        let size = f64::from(cfg.chunk_size_m);
        let radius = |r: f32| (f64::from(r) / size).ceil() as i32;
        let r = radius(cfg.proxy_radius_m);
        let width = (r as usize).saturating_mul(2).saturating_add(1);
        // Dense traversal is faster on a small map and caps pathological radii.
        if self.cells.len() <= width.saturating_mul(width).saturating_mul(4).max(4096) {
            for (i, &(p, s)) in self.cells.iter().enumerate() {
                visit(i, p, s);
            }
            return;
        }
        self.candidates.clear();
        self.candidates.extend(self.resident.iter().copied());
        let view = chunk_coord(sources.view, cfg.chunk_size_m);
        let predicted = chunk_coord(sources.predicted, cfg.chunk_size_m);
        let sim = chunk_coord(sources.simulation, cfg.chunk_size_m);
        let windows = [
            (view, r),
            (predicted, r),
            (sim, radius(cfg.active_radius_m)),
        ];
        for (c, rad) in windows.into_iter().chain(extra.iter().map(|&origin| {
            (
                chunk_coord(origin, cfg.chunk_size_m),
                radius(cfg.active_radius_m),
            )
        })) {
            let left = c.x.saturating_sub(rad);
            let right = c.x.saturating_add(rad);
            for z in c.z.saturating_sub(rad)..=c.z.saturating_add(rad) {
                let start = self.cells.partition_point(|(p, _)| (p.z, p.x) < (z, left));
                let count = self.cells[start..].partition_point(|(p, _)| (p.z, p.x) <= (z, right));
                self.candidates.extend(start..start + count);
            }
        }
        self.candidates.sort_unstable();
        self.candidates.dedup();
        for &i in &self.candidates {
            let (coord, current) = self.cells[i];
            visit(i, coord, current);
        }
    }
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
}
