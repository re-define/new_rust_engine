//! Generic runtime bridge from `engine-procgen::HiGenScheduler` to zero-entity `engine-world::FastGeoPage`s.
//!
//! Each streaming tick advances the multi-tier hierarchical PCG scheduler around the active camera,
//! converts `HiGenDelta::Generated` batches into immutable `Arc<FastGeoPage>` overlays carrying both
//! visual `FastGeoInstance`s (zero ECS entities!) and surrogate static `FastGeoCollider`s (synced to
//! `QueryWorld` & `RapierBackend`), and cleanly unmounts `HiGenDelta::Cleaned` pages on hysteresis exit.

use engine_core::{AssetId, EntityTags};
use engine_procgen::{HiGenConfig, HiGenDelta, HiGenScheduler, HiGenStats};
use engine_world::{FastGeoCollider, FastGeoInstance, FastGeoPage, FastGeoShape, World};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::{collections::HashMap, sync::Arc};

/// Deterministic scene surface provider sampled by `HiGenRuntime` on demand.
pub trait HiGenSurface: Send + Sync + 'static {
    fn height(&self, x: f32, z: f32) -> f32;
    fn normal(&self, x: f32, z: f32) -> Vec3;
    fn shore_distance(&self, x: f32, z: f32) -> f32;
    fn is_excluded(&self, x: f32, z: f32) -> bool;
}

/// Asset and collision descriptor bound to a `BiomeLayerRule::layer_id`.
#[derive(Clone, Debug)]
pub struct HiGenAssetSpec {
    pub mesh: AssetId,
    pub material: AssetId,
    pub assembly: AssetId,
    pub bounds_radius: f32,
    pub tags: EntityTags,
    pub max_draw_distance_m: f32,
    pub collider_shape: Option<FastGeoShape>,
    /// Vertical embedding into terrain (`> 0` sinks bases into sloped ground so bottoms never float).
    pub sink_y: f32,
    /// `[0.0, 1.0]` blend from upright `+Y` toward terrain surface normal.
    pub slope_align: f32,
}

impl Default for HiGenAssetSpec {
    fn default() -> Self {
        Self {
            mesh: AssetId::INVALID,
            material: AssetId::INVALID,
            assembly: AssetId::INVALID,
            bounds_radius: 1.0,
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD,
            max_draw_distance_m: 180.0,
            collider_shape: None,
            sink_y: 0.0,
            slope_align: 0.35,
        }
    }
}

/// Cumulative runtime telemetry for `HiGenRuntime` + mounted `FastGeoPage` overlays.
#[derive(Clone, Copy, Debug, Default)]
pub struct HiGenRuntimeStats {
    pub enabled: bool,
    pub resident_cells: u32,
    pub total_generated_cells: u64,
    pub total_cleaned_cells: u64,
    pub total_placements_generated: u64,
    pub last_frame: HiGenStats,
}

/// World-level runtime controller connecting `engine-procgen` `HiGenScheduler` to `World::mount_fast_geo_page`.
pub struct HiGenRuntime {
    scheduler: HiGenScheduler,
    surface: Arc<dyn HiGenSurface>,
    catalog: HashMap<u32, HiGenAssetSpec>,
    page_coords: HashMap<u32, IVec3>,
    stats: HiGenRuntimeStats,
}

impl HiGenRuntime {
    pub fn new(
        config: HiGenConfig,
        surface: Arc<dyn HiGenSurface>,
        catalog: HashMap<u32, HiGenAssetSpec>,
    ) -> Self {
        Self {
            scheduler: HiGenScheduler::new(config),
            surface,
            catalog,
            page_coords: HashMap::new(),
            stats: HiGenRuntimeStats {
                enabled: true,
                ..Default::default()
            },
        }
    }

    pub fn stats(&self) -> HiGenRuntimeStats {
        self.stats
    }

    pub fn tick(&mut self, world: &mut World, camera_pos: DVec3, camera_forward: Vec3) {
        let surf = Arc::clone(&self.surface);
        let deltas = self.scheduler.tick(
            camera_pos,
            camera_forward,
            |x, z| surf.height(x, z),
            |x, z| surf.normal(x, z),
            |x, z| surf.shore_distance(x, z),
            |x, z| surf.is_excluded(x, z),
        );
        let frame_stats = self.scheduler.last_stats();
        self.stats.resident_cells = frame_stats.resident_cells;
        self.stats.total_generated_cells += u64::from(frame_stats.generated_this_frame);
        self.stats.total_cleaned_cells += u64::from(frame_stats.cleaned_this_frame);
        self.stats.total_placements_generated += u64::from(frame_stats.placements_generated);
        self.stats.last_frame = frame_stats;

        if deltas.is_empty() {
            return;
        }

        for delta in deltas {
            match delta {
                HiGenDelta::Cleaned { page_tag, .. } => {
                    if let Some(coord) = self.page_coords.remove(&page_tag) {
                        world.unmount_fast_geo_page(coord, page_tag);
                    }
                }
                HiGenDelta::Generated(batch) => {
                    if batch.placements.is_empty() {
                        continue;
                    }
                    let center = DVec3::new(
                        f64::from(batch.world_origin_xz[0] + 0.5 * batch.grid_size_m),
                        0.0,
                        f64::from(batch.world_origin_xz[1] + 0.5 * batch.grid_size_m),
                    );
                    let coord = world.chunk_coord_for_pos(center);
                    let mut page = FastGeoPage::new(coord, batch.page_tag);
                    page.instances.reserve(batch.placements.len());
                    let mut col_idx = 0u32;

                    for p in &batch.placements {
                        let Some(spec) = self.catalog.get(&p.layer_id) else {
                            continue;
                        };
                        if !spec.mesh.is_valid() && !spec.assembly.is_valid() {
                            continue;
                        }
                        let n = surf
                            .normal(p.position.x, p.position.z)
                            .normalize_or(Vec3::Y);
                        let rot = orient_to_surface(n, p.yaw, spec.slope_align);
                        let pos = DVec3::new(
                            f64::from(p.position.x),
                            f64::from(p.position.y - spec.sink_y * p.scale),
                            f64::from(p.position.z),
                        );
                        let scale = Vec3::splat(p.scale.max(0.05));
                        page.instances.push(FastGeoInstance {
                            world_position: pos,
                            rotation: rot,
                            scale,
                            bounds_radius: spec.bounds_radius * p.scale.max(0.05),
                            mesh: spec.mesh,
                            material: spec.material,
                            assembly: spec.assembly,
                            tint: [1.0, 1.0, 1.0, 1.0],
                            tags: spec.tags,
                            max_draw_distance_m: spec.max_draw_distance_m,
                        });
                        if let Some(shape) = spec.collider_shape {
                            page.colliders.push(FastGeoCollider::new(
                                coord,
                                batch.page_tag,
                                col_idx,
                                pos,
                                rot,
                                scale,
                                shape,
                            ));
                            col_idx = col_idx.wrapping_add(1);
                        }
                    }

                    if !page.is_empty() {
                        page.compact_clusters(
                            world.config().chunk_size_m,
                            engine_world::FastGeoTransformMode::Auto,
                        );
                        self.page_coords.insert(batch.page_tag, coord);
                        world.mount_fast_geo_page(Arc::new(page));
                    }
                }
            }
        }
    }
}

fn orient_to_surface(normal: Vec3, yaw: f32, slope_align: f32) -> Quat {
    let blend = slope_align.clamp(0.0, 1.0);
    let up = Vec3::Y.lerp(normal, blend).normalize_or(Vec3::Y);
    let tilt = Quat::from_rotation_arc(Vec3::Y, up);
    (tilt * Quat::from_rotation_y(yaw)).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_procgen::{BiomeEvaluationOptions, BiomeLayerRule, HiGenTier};

    struct FlatSurface;
    impl HiGenSurface for FlatSurface {
        fn height(&self, _x: f32, _z: f32) -> f32 {
            4.0
        }
        fn normal(&self, _x: f32, _z: f32) -> Vec3 {
            Vec3::Y
        }
        fn shore_distance(&self, _x: f32, _z: f32) -> f32 {
            25.0
        }
        fn is_excluded(&self, _x: f32, _z: f32) -> bool {
            false
        }
    }

    #[test]
    fn higen_runtime_mounts_and_cleans_fast_geo_pages_and_colliders() -> anyhow::Result<()> {
        let mut world = World::new(Default::default(), 2)?;
        let cfg = HiGenConfig {
            world_seed: 7,
            tiers: vec![HiGenTier {
                grid_size_m: 32.0,
                generation_radius_m: 40.0,
                cleanup_radius_m: 56.0,
                max_cells_per_frame: 8,
                rules: vec![BiomeLayerRule {
                    layer_id: 1,
                    min_altitude: 0.0,
                    max_altitude: 50.0,
                    min_normal_y: 0.5,
                    max_normal_y: 1.0,
                    min_shore_dist: 1.0,
                    competition_radius: 4.0,
                    scale_range: [0.8, 1.2],
                    candidates_per_chunk: 24,
                }],
                options: BiomeEvaluationOptions::default(),
            }],
            direction_weight: 0.5,
            max_budget_ms: 4.0,
        };
        let mut catalog = HashMap::new();
        catalog.insert(
            1,
            HiGenAssetSpec {
                mesh: AssetId::from_path("test/mesh"),
                material: AssetId::from_path("test/material"),
                collider_shape: Some(FastGeoShape::Sphere { radius: 0.5 }),
                ..Default::default()
            },
        );
        let mut higen = HiGenRuntime::new(cfg, Arc::new(FlatSurface), catalog);
        higen.tick(&mut world, DVec3::ZERO, Vec3::NEG_Z);
        assert!(world.fast_geo_page_count() > 0);
        assert!(world.fast_geo_instance_count() > 0);
        assert_eq!(
            world.fast_geo_collider_count(),
            world.fast_geo_instance_count()
        );
        assert!(higen.stats().total_placements_generated > 0);

        // Move far away so hysteresis cleanup unmounts all initial pages.
        higen.tick(&mut world, DVec3::new(1000.0, 0.0, 1000.0), Vec3::NEG_Z);
        assert!(higen.stats().total_cleaned_cells > 0);
        Ok(())
    }
}
