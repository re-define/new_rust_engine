//! Zero-entity static visual + static collision fast path (`FastGeoPage`), inspired by
//! UE 5.10 `UFastGeoContainer` / `FFastGeoStaticMeshComponent`.
//!
//! Static world props, rocks, buildings, and foliage instances stored in a `FastGeoPage`
//! stream in and out as immutable `Arc<FastGeoPage>` batches directly into `FastGeoRegistry`
//! without allocating `EntityId`s, 64 KiB spatial arena blocks, or ECS archetype rows.
//!
//! Downstream consumers (`engine-runtime` physics sync & `engine-render-core` extraction)
//! drain `FastGeoDelta`s to register deterministic surrogate colliders and static draw
//! instances directly.

use anyhow::{Result, ensure};
use engine_core::{AssetId, EntityTags};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::{collections::HashMap, sync::Arc};

/// High bit set on all `FastGeoCollider::surrogate_key` values to guarantee complete
/// disjointness from normal `EntityId` indices.
pub const FAST_GEO_SURROGATE_BIT: u64 = 1u64 << 63;

/// Primitive or asset-backed static collision shape carried inside a `FastGeoPage`.
/// Kept independent of `engine-assets` / `engine-physics` to respect crate boundaries.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FastGeoShape {
    Box { half_extents: [f32; 3] },
    Sphere { radius: f32 },
    CapsuleY { half_height: f32, radius: f32 },
    ProxyAsset(AssetId),
}

impl FastGeoShape {
    pub fn is_valid(self) -> bool {
        match self {
            Self::Box { half_extents } => half_extents.iter().all(|&v| v.is_finite() && v > 0.0),
            Self::Sphere { radius } => radius.is_finite() && radius > 0.0,
            Self::CapsuleY {
                half_height,
                radius,
            } => {
                half_height.is_finite() && half_height >= 0.0 && radius.is_finite() && radius > 0.0
            }
            Self::ProxyAsset(id) => id.is_valid(),
        }
    }
}

/// Zero-entity static visual instance rendered directly from a streamed `FastGeoPage`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FastGeoInstance {
    pub world_position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub bounds_radius: f32,
    pub mesh: AssetId,
    pub material: AssetId,
    pub assembly: AssetId,
    pub tint: [f32; 4],
    pub tags: EntityTags,
    /// Optional max draw distance in metres (`0.0` = unlimited).
    pub max_draw_distance_m: f32,
}

impl Default for FastGeoInstance {
    fn default() -> Self {
        Self {
            world_position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            bounds_radius: 1.0,
            mesh: AssetId::INVALID,
            material: AssetId::INVALID,
            assembly: AssetId::INVALID,
            tint: [1.0, 1.0, 1.0, 1.0],
            tags: EntityTags::VISIBLE | EntityTags::CAST_SHADOW | EntityTags::CLUSTER_LOD,
            max_draw_distance_m: 0.0,
        }
    }
}

/// Zero-entity static collision proxy registered directly in `QueryWorld` and `RapierBackend`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FastGeoCollider {
    /// Deterministic non-ECS body key (high bit `FAST_GEO_SURROGATE_BIT` set).
    pub surrogate_key: u64,
    pub world_position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub shape: FastGeoShape,
    pub collision_layer: u32,
    pub collision_mask: u32,
}

impl FastGeoCollider {
    /// Compute a collision-free deterministic surrogate key for `(coord, page_tag, index)`.
    pub fn deterministic_key(coord: IVec3, page_tag: u32, index: u32) -> u64 {
        let mut h = ((coord.x as u64) & 0xffff_ffff)
            ^ (((coord.z as u64) & 0xffff_ffff) << 32)
            ^ ((coord.y as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        h ^= (u64::from(page_tag) << 32) | u64::from(index);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= h >> 31;
        h | FAST_GEO_SURROGATE_BIT
    }

    pub fn new(
        coord: IVec3,
        page_tag: u32,
        index: u32,
        world_position: DVec3,
        rotation: Quat,
        scale: Vec3,
        shape: FastGeoShape,
    ) -> Self {
        Self {
            surrogate_key: Self::deterministic_key(coord, page_tag, index),
            world_position,
            rotation,
            scale,
            shape,
            collision_layer: 1,
            collision_mask: u32::MAX,
        }
    }
}

/// Immutable streamed page of static visual instances and static collision proxies.
/// `page_tag == 0` is reserved for a chunk's primary `.wcell` v3 FastGeo layer;
/// non-zero tags support runtime `DataLayer` and `HiGen` PCG overlays on the same chunk.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FastGeoPage {
    pub coord: IVec3,
    pub page_tag: u32,
    pub instances: Vec<FastGeoInstance>,
    pub colliders: Vec<FastGeoCollider>,
}

impl FastGeoPage {
    pub fn new(coord: IVec3, page_tag: u32) -> Self {
        Self {
            coord,
            page_tag,
            instances: Vec::new(),
            colliders: Vec::new(),
        }
    }

    #[inline]
    pub fn key(&self) -> FastGeoPageKey {
        FastGeoPageKey {
            coord: self.coord,
            page_tag: self.page_tag,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty() && self.colliders.is_empty()
    }

    pub fn validate(&self) -> Result<()> {
        for inst in &self.instances {
            ensure!(
                inst.world_position.is_finite()
                    && inst.rotation.is_normalized()
                    && inst.scale.is_finite()
                    && inst.bounds_radius.is_finite()
                    && inst.bounds_radius >= 0.0
                    && inst.max_draw_distance_m.is_finite()
                    && inst.max_draw_distance_m >= 0.0,
                "invalid FastGeoInstance in {:?}",
                self.coord
            );
        }
        for col in &self.colliders {
            ensure!(
                col.world_position.is_finite()
                    && col.rotation.is_normalized()
                    && col.scale.is_finite()
                    && col.shape.is_valid(),
                "invalid FastGeoCollider in {:?}",
                self.coord
            );
        }
        Ok(())
    }
}

/// Composite lookup key `(chunk_coord, page_tag)` for active `FastGeoPage`s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FastGeoPageKey {
    pub coord: IVec3,
    pub page_tag: u32,
}

/// Lifecycle delta emitted whenever a `FastGeoPage` mounts or unmounts.
#[derive(Clone, Debug)]
pub enum FastGeoDelta {
    Mounted {
        key: FastGeoPageKey,
        page: Arc<FastGeoPage>,
    },
    Unmounted {
        key: FastGeoPageKey,
        page: Arc<FastGeoPage>,
    },
}

/// World-owned registry of resident `FastGeoPage`s with zero ECS entity allocations.
#[derive(Default)]
pub struct FastGeoRegistry {
    pages: HashMap<FastGeoPageKey, Arc<FastGeoPage>>,
    deltas: Vec<FastGeoDelta>,
    total_instances: usize,
    total_colliders: usize,
    version: u64,
}

impl FastGeoRegistry {
    pub fn mount(&mut self, page: Arc<FastGeoPage>) {
        let key = page.key();
        if let Some(existing) = self.pages.get(&key)
            && Arc::ptr_eq(existing, &page)
        {
            return;
        }
        if let Some(old) = self.pages.remove(&key) {
            self.total_instances -= old.instances.len();
            self.total_colliders -= old.colliders.len();
            self.deltas.push(FastGeoDelta::Unmounted { key, page: old });
        }
        if !page.is_empty() {
            self.total_instances += page.instances.len();
            self.total_colliders += page.colliders.len();
            self.deltas.push(FastGeoDelta::Mounted {
                key,
                page: page.clone(),
            });
            self.pages.insert(key, page);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub fn unmount(&mut self, key: FastGeoPageKey) -> bool {
        let Some(old) = self.pages.remove(&key) else {
            return false;
        };
        self.total_instances -= old.instances.len();
        self.total_colliders -= old.colliders.len();
        self.deltas.push(FastGeoDelta::Unmounted { key, page: old });
        self.version = self.version.wrapping_add(1);
        true
    }

    pub fn unmount_primary_for_chunk(&mut self, coord: IVec3) -> bool {
        self.unmount(FastGeoPageKey { coord, page_tag: 0 })
    }

    pub fn unmount_all_for_chunk(&mut self, coord: IVec3) {
        let keys: Vec<FastGeoPageKey> = self
            .pages
            .keys()
            .copied()
            .filter(|k| k.coord == coord)
            .collect();
        for key in keys {
            self.unmount(key);
        }
    }

    #[inline]
    pub fn get(&self, key: FastGeoPageKey) -> Option<&Arc<FastGeoPage>> {
        self.pages.get(&key)
    }

    #[inline]
    pub fn pages(&self) -> impl Iterator<Item = &Arc<FastGeoPage>> {
        self.pages.values()
    }

    #[inline]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    #[inline]
    pub fn instance_count(&self) -> usize {
        self.total_instances
    }

    #[inline]
    pub fn collider_count(&self) -> usize {
        self.total_colliders
    }

    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn drain_deltas(&mut self) -> Vec<FastGeoDelta> {
        std::mem::take(&mut self.deltas)
    }

    pub fn pending_deltas(&self) -> &[FastGeoDelta] {
        &self.deltas
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkBlueprint, StreamSources, World};

    #[test]
    fn fast_geo_streams_without_entities_or_arena_blocks_and_survives_proxy_detail_swaps()
    -> Result<()> {
        let mut world = World::new(Default::default(), 1)?;
        let mut page = FastGeoPage::new(IVec3::ZERO, 0);
        for i in 0..128u32 {
            page.instances.push(FastGeoInstance {
                world_position: DVec3::new(i as f64, 0.0, 0.0),
                mesh: AssetId(10),
                material: AssetId(20),
                ..Default::default()
            });
            page.colliders.push(FastGeoCollider::new(
                IVec3::ZERO,
                0,
                i,
                DVec3::new(i as f64, 0.0, 0.0),
                Quat::IDENTITY,
                Vec3::ONE,
                FastGeoShape::Sphere { radius: 1.0 },
            ));
        }
        world.register_chunk_blueprint(ChunkBlueprint {
            coord: IVec3::ZERO,
            fast_geo: Some(Arc::new(page)),
            ..Default::default()
        });

        // Cold enter into ProxyOnly: FastGeo mounts with 0 entities & 0 arena blocks!
        let far = StreamSources::camera(DVec3::X * 900.0);
        let stats = world.stream_sync(far)?;
        assert_eq!(stats.total_entities, 0);
        assert_eq!(world.arena().used_blocks_count(), 0);
        assert_eq!(stats.fast_geo_pages, 1);
        assert_eq!(stats.fast_geo_instances, 128);
        assert_eq!(stats.fast_geo_colliders, 128);
        let deltas = world.drain_fast_geo_deltas();
        assert_eq!(deltas.len(), 1);
        assert!(matches!(deltas[0], FastGeoDelta::Mounted { .. }));

        // Transition ProxyOnly -> ActiveSim: FastGeo stays mounted without churning deltas!
        let near = StreamSources::camera(DVec3::ZERO);
        let stats_near = world.stream_sync(near)?;
        assert_eq!(stats_near.fast_geo_pages, 1);
        assert_eq!(world.drain_fast_geo_deltas().len(), 0);

        // Move away -> Unloaded: FastGeo unmounts cleanly.
        let away = StreamSources::camera(DVec3::X * 5000.0);
        let stats_away = world.stream_sync(away)?;
        assert_eq!(stats_away.fast_geo_pages, 0);
        assert_eq!(stats_away.fast_geo_instances, 0);
        assert_eq!(stats_away.fast_geo_colliders, 0);
        let deltas = world.drain_fast_geo_deltas();
        assert_eq!(deltas.len(), 1);
        assert!(matches!(deltas[0], FastGeoDelta::Unmounted { .. }));
        Ok(())
    }
}
