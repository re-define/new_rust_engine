//! Generic runtime bridge from `engine-procgen::HiGenScheduler` to zero-entity `engine-world::FastGeoPage`s.
//!
//! Each streaming tick advances the multi-tier hierarchical PCG scheduler around the active camera,
//! converts `HiGenDelta::Generated` batches into immutable `Arc<FastGeoPage>` overlays carrying both
//! visual `FastGeoInstance`s (zero ECS entities!) and surrogate static `FastGeoCollider`s (synced to
//! `QueryWorld` & `RapierBackend`), and cleanly unmounts `HiGenDelta::Cleaned` pages on hysteresis exit.

use engine_core::{AssetId, EntityTags};
pub use engine_procgen::TerrainSurface as HiGenSurface;
use engine_procgen::{HiGenCellKey, HiGenConfig, HiGenDelta, HiGenScheduler, HiGenStats};
use engine_world::{FastGeoCollider, FastGeoInstance, FastGeoPage, FastGeoShape, World};
use glam::{DVec3, Quat, Vec3};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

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
    publications: HashMap<HiGenCellKey, Weak<FastGeoPage>>,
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
            publications: HashMap::new(),
            stats: HiGenRuntimeStats {
                enabled: true,
                ..Default::default()
            },
        }
    }

    pub fn stats(&self) -> HiGenRuntimeStats {
        self.stats
    }

    pub(crate) fn install(self, world: &mut World, slot: &mut Option<Self>) {
        if let Some(old) = slot.replace(self) {
            for page in old.publications.into_values() {
                Self::retire(world, page);
            }
        }
    }

    // The same key may already name a newer publication. A weak identity
    // neither pins an externally retired page nor accepts its replacement.
    fn retire(world: &mut World, published: Weak<FastGeoPage>) {
        if let Some(page) = published.upgrade()
            && world
                .fast_geo_page(page.coord, page.page_tag)
                .is_some_and(|current| Arc::ptr_eq(current, &page))
        {
            world.unmount_fast_geo_page(page.coord, page.page_tag);
        }
    }

    pub fn tick(&mut self, world: &mut World, camera_pos: DVec3, camera_forward: Vec3) {
        let surf = self.surface.as_ref();
        let deltas = self
            .scheduler
            .tick_surface(camera_pos, camera_forward, surf);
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
                HiGenDelta::Cleaned { key, .. } => {
                    if let Some(page) = self.publications.remove(&key) {
                        Self::retire(world, page);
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
                        let scale_s = p.scale.max(0.05);
                        let scale = Vec3::splat(scale_s);
                        page.instances.push(FastGeoInstance {
                            world_position: pos,
                            rotation: rot,
                            scale,
                            bounds_radius: spec.bounds_radius * scale_s,
                            mesh: spec.mesh,
                            material: spec.material,
                            assembly: spec.assembly,
                            tint: [1.0, 1.0, 1.0, 1.0],
                            tags: spec.tags,
                            max_draw_distance_m: spec.max_draw_distance_m,
                        });
                        if let Some(shape) = spec.collider_shape {
                            page.colliders
                                .push(FastGeoCollider::new(pos, rot, scale, shape));
                        }
                    }

                    if !page.is_empty() {
                        page.compact_clusters(
                            world.config().chunk_size_m,
                            engine_world::FastGeoTransformMode::Auto,
                        );
                        let page = Arc::new(page);
                        self.publications.insert(batch.key, Arc::downgrade(&page));
                        world.mount_fast_geo_page(page);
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

    fn scatter_layer() -> HiGenRuntime {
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
        HiGenRuntime::new(cfg, Arc::new(FlatSurface), catalog)
    }

    #[test]
    fn higen_runtime_mounts_and_cleans_fast_geo_pages_and_colliders() -> anyhow::Result<()> {
        let mut world = World::new(Default::default(), 2)?;
        let mut higen = scatter_layer();
        higen.tick(&mut world, DVec3::ZERO, Vec3::NEG_Z);
        assert!(world.fast_geo_page_count() > 0);
        assert!(world.fast_geo_instance_count() > 0);
        assert_eq!(
            world.fast_geo_collider_count(),
            world.fast_geo_instance_count()
        );
        assert!(higen.stats().total_placements_generated > 0);

        // Replace one publication under its old key. A delayed cleanup
        // belongs to the original allocation, even if it is still in flight.
        let original = world.fast_geo_pages().next().unwrap().clone();
        let replacement = Arc::new((*original).clone());
        world.mount_fast_geo_page(replacement.clone());
        higen.tick(&mut world, DVec3::new(1000.0, 0.0, 1000.0), Vec3::NEG_Z);
        assert!(higen.stats().total_cleaned_cells > 0);
        assert!(
            world
                .fast_geo_page(original.coord, original.page_tag)
                .is_some_and(|p| Arc::ptr_eq(p, &replacement))
        );
        Ok(())
    }

    #[test]
    fn replacing_higen_retires_the_old_layers_geometry_and_collision() -> anyhow::Result<()> {
        let mut sim = crate::SimRuntime::new(crate::SimConfig {
            worker_threads: 1,
            world_arena_mib: 2,
            ..Default::default()
        })?;
        let mut higen = scatter_layer();
        higen.tick(&mut sim.world, DVec3::ZERO, Vec3::NEG_Z);
        sim.install_higen(higen);
        let mut bindings = crate::BodyBindings::default();
        let mut queries = engine_physics::QueryWorld::default();
        let mut sync = |sim: &mut crate::SimRuntime| {
            let mut input = engine_physics::PhysicsInputBuffer::default();
            bindings.sync(&mut sim.world, &sim.assets, &Default::default(), &mut input);
            queries.sync_inputs(&input, 0);
            queries.len()
        };
        let resident = sync(&mut sim);
        assert_eq!(resident, sim.world.fast_geo_instance_count());
        assert!(resident > 0);
        sim.install_higen(scatter_layer());
        assert_eq!(sync(&mut sim), 0);
        assert_eq!(sim.world.fast_geo_page_count(), 0);
        assert_eq!(sim.world.fast_geo_instance_count(), 0);

        // An external unload must release the allocation immediately.
        // Reinstalling the generator cannot then remove a newer page.
        let mut next = scatter_layer();
        next.tick(&mut sim.world, DVec3::ZERO, Vec3::NEG_Z);
        sim.install_higen(next);
        let page = sim.world.fast_geo_pages().next().unwrap();
        let expired = Arc::downgrade(page);
        let manual = Arc::new((**page).clone());
        assert!(
            sim.world
                .unmount_fast_geo_page(manual.coord, manual.page_tag)
        );
        assert!(expired.upgrade().is_none());
        sim.world.mount_fast_geo_page(manual.clone());
        sim.install_higen(scatter_layer());
        assert_eq!(sim.world.fast_geo_page_count(), 1);
        assert_eq!(sync(&mut sim), manual.colliders.len());
        Ok(())
    }
}
