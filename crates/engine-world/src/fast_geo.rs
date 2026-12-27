//! Zero-entity static visual + static collision fast path (`FastGeoPage`), inspired by
//! UE 5.10 `UFastGeoContainer` / `FFastGeoComponentCluster` / `UFastGeoWorldPartitionRuntimeCellTransformer`.
//!
//! Static world props, rocks, buildings, and foliage instances stored in a `FastGeoPage`
//! stream in and out as immutable `Arc<FastGeoPage>` batches directly into `FastGeoRegistry`
//! without allocating `EntityId`s, 64 KiB spatial arena blocks, or ECS archetype rows.
//!
//! Static visuals are grouped into type-homogeneous `FastGeoStaticCluster` batches with
//! UE 5.10 `Auto` adaptive FP32/FP64 transform compression (`ε_p = 5e-4 m`, `ε_r = 1e-4`,
//! `ε_s = 1e-4`), while static colliders extract directly into deterministic `FastGeoCollider`
//! proxies synced to `QueryWorld` and `RapierBackend`.

mod registry;
#[cfg(test)]
mod tests;

pub use registry::{FastGeoDelta, FastGeoPageKey, FastGeoRegistry};

use crate::{ChunkBlueprint, EntitySpawnDesc};
use anyhow::{Result, ensure};
use engine_core::{AssetId, EntityTags};
use glam::{DVec3, IVec3, Quat, Vec3};
use std::{collections::BTreeMap, sync::Arc};

/// High bit set on all `FastGeoCollider::surrogate_key` values to guarantee complete
/// disjointness from normal `EntityId` indices.
pub const FAST_GEO_SURROGATE_BIT: u64 = 1u64 << 63;

/// UE 5.10 `Auto` FP32 position round-trip validation tolerance (`0.05 cm = 5e-4 m`).
pub const FAST_GEO_POS_TOLERANCE_M: f64 = 5e-4;

/// Transform storage policy matching UE 5.10 `EFastGeoTransformStorageMode`.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FastGeoTransformMode {
    /// Validate cell-relative FP32 round-trip error against UE tolerances (`5e-4 m`, `1e-4`);
    /// use compact FP32 when all instances pass, otherwise fall back to full FP64.
    #[default]
    Auto,
    /// Always store cell-relative FP32 transforms.
    CompressedFp32,
    /// Always store full-precision world FP64 transforms.
    UncompressedFp64,
}

/// Compact cell-relative FP32 instance transform inside a `FastGeoStaticCluster` (44 bytes).
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FastGeoCompressedInstance {
    pub local_position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub bounds_radius: f32,
}

/// Full-precision FP64 world transform fallback inside a `FastGeoStaticCluster`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FastGeoUncompressedInstance {
    pub world_position: DVec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub bounds_radius: f32,
}

/// Transform array backing a `FastGeoStaticCluster` (compressed FP32 or full FP64).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum FastGeoTransformStorage {
    CompressedFp32 {
        cell_origin: DVec3,
        instances: Vec<FastGeoCompressedInstance>,
    },
    UncompressedFp64 {
        instances: Vec<FastGeoUncompressedInstance>,
    },
}

impl FastGeoTransformStorage {
    /// Build compressed or uncompressed transform storage according to `mode`, validating
    /// UE 5.10 FP32 precision tolerances in `FastGeoTransformMode::Auto`.
    pub fn pack(
        cell_origin: DVec3,
        raw: Vec<FastGeoUncompressedInstance>,
        mode: FastGeoTransformMode,
    ) -> Self {
        if mode == FastGeoTransformMode::UncompressedFp64 || raw.is_empty() {
            return Self::UncompressedFp64 { instances: raw };
        }
        let mut compressed = Vec::with_capacity(raw.len());
        let mut fits_fp32 = true;
        for inst in &raw {
            let rel = inst.world_position - cell_origin;
            let rel_f32 = [rel.x as f32, rel.y as f32, rel.z as f32];
            let rot = inst.rotation.normalize();
            let rot_arr = rot.to_array();
            let scl_arr = inst.scale.to_array();
            if mode == FastGeoTransformMode::Auto {
                let recon = cell_origin
                    + DVec3::new(
                        f64::from(rel_f32[0]),
                        f64::from(rel_f32[1]),
                        f64::from(rel_f32[2]),
                    );
                let pos_err = (recon - inst.world_position).abs().max_element();
                if !rel_f32.iter().all(|v| v.is_finite()) || pos_err > FAST_GEO_POS_TOLERANCE_M {
                    fits_fp32 = false;
                    break;
                }
            }
            compressed.push(FastGeoCompressedInstance {
                local_position: rel_f32,
                rotation: rot_arr,
                scale: scl_arr,
                bounds_radius: inst.bounds_radius,
            });
        }
        if fits_fp32 {
            Self::CompressedFp32 {
                cell_origin,
                instances: compressed,
            }
        } else {
            Self::UncompressedFp64 { instances: raw }
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::CompressedFp32 { instances, .. } => instances.len(),
            Self::UncompressedFp64 { instances } => instances.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_compressed(&self) -> bool {
        matches!(self, Self::CompressedFp32 { .. })
    }

    /// Iterate world-space `(position, rotation, scale, bounds_radius)` for every instance.
    pub fn for_each_world(&self, mut visit: impl FnMut(usize, DVec3, Quat, Vec3, f32)) {
        match self {
            Self::CompressedFp32 {
                cell_origin,
                instances,
            } => {
                let origin = *cell_origin;
                for (i, inst) in instances.iter().enumerate() {
                    let pos = origin
                        + DVec3::new(
                            f64::from(inst.local_position[0]),
                            f64::from(inst.local_position[1]),
                            f64::from(inst.local_position[2]),
                        );
                    let rot = Quat::from_array(inst.rotation).normalize();
                    visit(
                        i,
                        pos,
                        rot,
                        Vec3::from_array(inst.scale),
                        inst.bounds_radius,
                    );
                }
            }
            Self::UncompressedFp64 { instances } => {
                for (i, inst) in instances.iter().enumerate() {
                    visit(
                        i,
                        inst.world_position,
                        inst.rotation,
                        inst.scale,
                        inst.bounds_radius,
                    );
                }
            }
        }
    }

    pub fn validate(&self, coord: IVec3) -> Result<()> {
        match self {
            Self::CompressedFp32 {
                cell_origin,
                instances,
            } => {
                ensure!(
                    cell_origin.is_finite(),
                    "invalid FastGeoStaticCluster origin in {coord:?}"
                );
                for inst in instances {
                    let q = Quat::from_array(inst.rotation);
                    ensure!(
                        inst.local_position.iter().all(|v| v.is_finite())
                            && q.is_finite()
                            && q.length_squared() > 0.5
                            && inst.scale.iter().all(|v| v.is_finite())
                            && inst.bounds_radius.is_finite()
                            && inst.bounds_radius >= 0.0,
                        "invalid compressed FastGeo transform in {coord:?}"
                    );
                }
            }
            Self::UncompressedFp64 { instances } => {
                for inst in instances {
                    ensure!(
                        inst.world_position.is_finite()
                            && inst.rotation.is_normalized()
                            && inst.scale.is_finite()
                            && inst.bounds_radius.is_finite()
                            && inst.bounds_radius >= 0.0,
                        "invalid uncompressed FastGeo transform in {coord:?}"
                    );
                }
            }
        }
        Ok(())
    }
}

/// Deterministic grouping key for type-homogeneous `FastGeoStaticCluster` batches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ClusterKey {
    mesh: AssetId,
    material: AssetId,
    assembly: AssetId,
    tint_bits: [u32; 4],
    tags_bits: u128,
    max_draw_distance_bits: u32,
}

/// Type-homogeneous static geometry batch matching UE 5.10 `FFastGeoComponentCluster`
/// / `FFastGeoInstancedStaticMeshComponent`. Resolves mesh/material/assembly once per cluster
/// and stores compressed cell-relative FP32 (or auto-promoted FP64) instance transforms.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FastGeoStaticCluster {
    pub mesh: AssetId,
    pub material: AssetId,
    pub assembly: AssetId,
    pub tint: [f32; 4],
    pub tags: EntityTags,
    pub max_draw_distance_m: f32,
    pub bounds_min: DVec3,
    pub bounds_max: DVec3,
    pub transforms: FastGeoTransformStorage,
}

impl FastGeoStaticCluster {
    #[inline]
    pub fn len(&self) -> usize {
        self.transforms.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.transforms.is_empty()
    }

    #[inline]
    pub fn is_compressed(&self) -> bool {
        self.transforms.is_compressed()
    }

    pub fn validate(&self, coord: IVec3) -> Result<()> {
        ensure!(
            self.bounds_min.is_finite()
                && self.bounds_max.is_finite()
                && self.max_draw_distance_m.is_finite()
                && self.max_draw_distance_m >= 0.0,
            "invalid FastGeoStaticCluster metadata in {coord:?}"
        );
        self.transforms.validate(coord)
    }
}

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

/// Zero-entity static visual instance (compacted into `FastGeoStaticCluster` via `compact_clusters`).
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
        let seed = ((coord.x as u64) & 0xffff_ffff)
            ^ (((coord.z as u64) & 0xffff_ffff) << 32)
            ^ ((coord.y as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            ^ ((u64::from(page_tag) << 32) | u64::from(index));
        engine_core::splitmix64(seed) | FAST_GEO_SURROGATE_BIT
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

/// Immutable streamed page of static visual clusters, flat instances, and static collision proxies.
/// `page_tag == 0` is reserved for a chunk's primary `.wcell` v3 FastGeo layer;
/// non-zero tags support runtime `DataLayer` and `HiGen` PCG overlays on the same chunk.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FastGeoPage {
    pub coord: IVec3,
    pub page_tag: u32,
    /// Type-homogeneous compacted visual batches with UE `Auto` FP32/FP64 transform storage.
    pub clusters: Vec<FastGeoStaticCluster>,
    /// Optional uncompacted flat instances (call `compact_clusters` to merge into `clusters`).
    pub instances: Vec<FastGeoInstance>,
    pub colliders: Vec<FastGeoCollider>,
}

impl FastGeoPage {
    pub fn new(coord: IVec3, page_tag: u32) -> Self {
        Self {
            coord,
            page_tag,
            clusters: Vec::new(),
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
    pub fn total_instance_count(&self) -> usize {
        self.instances.len()
            + self
                .clusters
                .iter()
                .map(FastGeoStaticCluster::len)
                .sum::<usize>()
    }

    #[inline]
    pub fn cluster_count(&self) -> usize {
        self.clusters.len()
    }

    #[inline]
    pub fn compressed_cluster_count(&self) -> usize {
        self.clusters.iter().filter(|c| c.is_compressed()).count()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.clusters.is_empty() && self.instances.is_empty() && self.colliders.is_empty()
    }

    /// Group all flat `self.instances` into type-homogeneous `FastGeoStaticCluster` batches
    /// using cell-centered UE `Auto` FP32/FP64 transform compression, then clear `self.instances`.
    pub fn compact_clusters(&mut self, chunk_size_m: f32, mode: FastGeoTransformMode) {
        if self.instances.is_empty() {
            return;
        }
        let s = f64::from(chunk_size_m.max(1.0));
        let cell_origin = DVec3::new(
            (f64::from(self.coord.x) + 0.5) * s,
            0.0,
            (f64::from(self.coord.z) + 0.5) * s,
        );
        let mut groups: BTreeMap<ClusterKey, (FastGeoInstance, Vec<FastGeoUncompressedInstance>)> =
            BTreeMap::new();
        for inst in self.instances.drain(..) {
            let key = ClusterKey {
                mesh: inst.mesh,
                material: inst.material,
                assembly: inst.assembly,
                tint_bits: inst.tint.map(f32::to_bits),
                tags_bits: inst.tags.0,
                max_draw_distance_bits: inst.max_draw_distance_m.to_bits(),
            };
            let entry = groups.entry(key).or_insert_with(|| (inst, Vec::new()));
            entry.1.push(FastGeoUncompressedInstance {
                world_position: inst.world_position,
                rotation: inst.rotation.normalize(),
                scale: inst.scale,
                bounds_radius: inst.bounds_radius,
            });
        }
        self.clusters.reserve(groups.len());
        for (_, (sample, raw)) in groups {
            let mut bmin = DVec3::splat(f64::INFINITY);
            let mut bmax = DVec3::splat(f64::NEG_INFINITY);
            for r in &raw {
                let rad = f64::from(r.bounds_radius.max(0.0));
                bmin = bmin.min(r.world_position - DVec3::splat(rad));
                bmax = bmax.max(r.world_position + DVec3::splat(rad));
            }
            let transforms = FastGeoTransformStorage::pack(cell_origin, raw, mode);
            self.clusters.push(FastGeoStaticCluster {
                mesh: sample.mesh,
                material: sample.material,
                assembly: sample.assembly,
                tint: sample.tint,
                tags: sample.tags,
                max_draw_distance_m: sample.max_draw_distance_m,
                bounds_min: bmin,
                bounds_max: bmax,
                transforms,
            });
        }
    }

    pub fn validate(&self) -> Result<()> {
        for cluster in &self.clusters {
            cluster.validate(self.coord)?;
        }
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
