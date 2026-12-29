//! Cook/load-time cell transformer migrating eligible static visuals and static colliders
//! from `ChunkBlueprint` ECS rows into zero-entity `FastGeoPage` batches.

use super::{FastGeoCollider, FastGeoInstance, FastGeoPage, FastGeoShape, FastGeoTransformMode};
use crate::{ChunkBlueprint, EntitySpawnDesc};
use engine_core::{AssetId, EntityTags};
use std::sync::Arc;

/// Summary metrics returned by `FastGeoCellTransformer::transform_blueprint`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastGeoTransformStats {
    pub transformed_visuals: usize,
    pub transformed_colliders: usize,
    pub clusters_created: usize,
    pub compressed_clusters: usize,
}

/// Cook/load-time cell transformer matching UE 5.10 `UFastGeoWorldPartitionRuntimeCellTransformer`.
///
/// Strips eligible unnamed static visuals and static colliders out of `ChunkBlueprint` ECS rows
/// into zero-entity `FastGeoPage::clusters` (type-homogeneous + UE `Auto` FP32/FP64 compression)
/// and `FastGeoPage::colliders`. Dynamic actors, lights, named entities, and custom gameplay tags
/// remain untouched as ECS entities.
#[derive(Clone, Copy, Debug)]
pub struct FastGeoCellTransformer {
    pub chunk_size_m: f32,
    pub transform_mode: FastGeoTransformMode,
    /// Pack eligible unnamed static visuals in `detail_entities` into `FastGeoStaticCluster`s.
    pub pack_detail_visuals: bool,
    /// Pack eligible unnamed static visuals in `shared_entities` into `FastGeoStaticCluster`s.
    /// Set `false` when `StaticScene` HLOD handles horizon visuals separately.
    pub pack_shared_visuals: bool,
}

impl Default for FastGeoCellTransformer {
    fn default() -> Self {
        Self {
            chunk_size_m: 128.0,
            transform_mode: FastGeoTransformMode::Auto,
            pack_detail_visuals: true,
            pack_shared_visuals: true,
        }
    }
}

impl FastGeoCellTransformer {
    fn is_eligible_static(d: &EntitySpawnDesc) -> bool {
        use EntityTags as T;
        let allowed = T::SPATIALLY_LOADED
            | T::VISIBLE
            | T::CAST_SHADOW
            | T::CLUSTER_LOD
            | T::TRADITIONAL_MESH
            | T::VOXEL_FOLIAGE
            | T::WIND_ANIMATED
            | T::STATIC_COLLIDER
            | T::PHYSICS_CAPABLE;
        d.name.is_empty()
            && d.can_share_visual()
            && d.tags.contains(T::SPATIALLY_LOADED)
            && !d.tags.intersects(!allowed)
    }

    /// Transform a single `ChunkBlueprint` in-place, migrating static visuals and static colliders
    /// into `bp.fast_geo` (`FastGeoPage::clusters` + `FastGeoPage::colliders`).
    pub fn transform_blueprint(&self, bp: &mut ChunkBlueprint) -> FastGeoTransformStats {
        let mut stats = FastGeoTransformStats::default();
        let mut page = bp
            .fast_geo
            .take()
            .map(|arc| (*arc).clone())
            .unwrap_or_else(|| FastGeoPage::new(bp.coord, 0));
        let mut col_idx = page.colliders.len() as u32;

        let mut process_layer = |rows: &mut Vec<EntitySpawnDesc>, pack_visuals: bool| {
            for mut d in std::mem::take(rows) {
                if !Self::is_eligible_static(&d) {
                    rows.push(d);
                    continue;
                }
                let has_visual = d.tags.contains(EntityTags::VISIBLE)
                    && (d.mesh.is_valid() || d.assembly.is_valid());
                let has_collider = d.physics_proxy.is_valid()
                    && d.tags
                        .contains(EntityTags::STATIC_COLLIDER | EntityTags::PHYSICS_CAPABLE);

                if has_collider {
                    page.colliders.push(FastGeoCollider::new(
                        bp.coord,
                        page.page_tag,
                        col_idx,
                        d.world_position,
                        d.rotation.normalize(),
                        d.scale,
                        FastGeoShape::ProxyAsset(d.physics_proxy),
                    ));
                    col_idx = col_idx.wrapping_add(1);
                    stats.transformed_colliders += 1;
                }

                // Assemblies never enter StaticScene HLOD, so FastGeo always accelerates them.
                let pack_this_visual = has_visual && (pack_visuals || d.assembly.is_valid());
                if pack_this_visual {
                    page.instances.push(FastGeoInstance {
                        world_position: d.world_position,
                        rotation: d.rotation.normalize(),
                        scale: d.scale,
                        bounds_radius: d.bounds_radius,
                        mesh: d.mesh,
                        material: d.material,
                        assembly: d.assembly,
                        tint: d.tint,
                        tags: d
                            .tags
                            .without(EntityTags::STATIC_COLLIDER | EntityTags::PHYSICS_CAPABLE),
                        max_draw_distance_m: 0.0,
                    });
                    stats.transformed_visuals += 1;
                } else if has_visual {
                    // Collider moved to FastGeo; strip collider bits so StaticScene HLOD can pack visual.
                    if has_collider {
                        d.physics_proxy = AssetId::INVALID;
                        d.tags
                            .remove(EntityTags::STATIC_COLLIDER | EntityTags::PHYSICS_CAPABLE);
                    }
                    rows.push(d);
                } else if !has_collider {
                    rows.push(d);
                }
            }
        };

        process_layer(&mut bp.detail_entities, self.pack_detail_visuals);
        process_layer(&mut bp.shared_entities, self.pack_shared_visuals);

        let clusters_before = page.clusters.len();
        page.compact_clusters(self.chunk_size_m, self.transform_mode);
        stats.clusters_created = page.clusters.len().saturating_sub(clusters_before);
        stats.compressed_clusters = page.compressed_cluster_count();

        if !page.is_empty() {
            bp.fast_geo = Some(Arc::new(page));
        }
        stats
    }
}
