//! Mesh-local cluster geometry is shared by all placements. A camera-relative
//! TLAS is rebuilt into the retired frame slot; BLAS addresses remain stable.

mod dag_blas;
mod khr_blas;
mod persistent;
mod skinned;
mod static_emit;
mod surfaces;
#[cfg(test)]
mod tests;
mod wind;

pub(crate) use dag_blas::BlasPipelines;
pub use khr_blas::KhrBlasPool;
pub(crate) use persistent::RayUpdatePipelines;

use crate::geometry_streaming::{ClasPagePool, ClasPipelines, GeometryStreamingSystem};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use dag_blas::DagBlasPool;
use engine_assets::{
    AssetRegistry, MaterialKey, MeshAsset, NaniteAssemblyAsset, cluster_templates::ClusterTemplate,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use skinned::{BindVertex, Pose, SkinPush, SkinnedBatch, instance_parts};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};
use surfaces::{Batch, Blas, Surface, append_attributes};

// Re-export `RdgQueue` for `wind.rs` (`use super::*;`).
use crate::RdgQueue;

#[derive(Default)]
struct Slot {
    top: Option<RayTopLevel>,
    skin: Option<SkinnedBatch>,
    wind: wind::Pool,
    wind_scratch: SharedScratchPool,
    resources: BuildResources,
}

#[derive(Default)]
pub struct RayScene {
    slots: [Slot; MAX_FRAMES_IN_FLIGHT],
    /// Articulated rigid-part batches (removed in Phase 4).
    resident: Vec<(Vec<AssetId>, Batch)>,
    bottom: HashMap<AssetId, Blas>,
    /// Per-Page NV CLAS compacted pool synchronized 1:1 with `GeometryStreamingSystem`.
    clas_pool: ClasPagePool,
    /// GPU-driven `.ndag` Cluster-BLAS compacted pool (`row.batch == 0` zero-copy hits).
    dag_blas: DagBlasPool,
    /// In-memory `ClusterTemplate` cache for dynamic wind/skinned meshes (removed in Phase 4).
    templates: HashMap<AssetId, Arc<ClusterTemplate>>,
    /// Per-`AssetId` read-only wind templates + NV templates shared across poses and flight slots.
    shared_wind: HashMap<AssetId, Arc<wind::SharedWindAsset>>,
    /// Standard KHR triangle BLAS cache (non-DAG meshes like water on NV, all meshes on KHR GPUs).
    khr_pool: khr_blas::KhrBlasPool,
    // Empty lists memoize meshes that require per-vertex skinning.
    articulated: HashMap<AssetId, Vec<(u32, Blas)>>,
    epoch: u64,
    touched: HashMap<AssetId, u64>,
    tlas: u64,
    demand: crate::config::RayDemand,
    pub bindings: u64,
    pub cutouts: u64,
    // From the actual TLAS rows, including non-casters. Shadow cutouts
    // alone cannot decide whether a surface query needs alpha testing.
    fixed_opaque: bool,
    reads: Vec<BufferHandle>,
    selected_wind: HashSet<(AssetId, u32)>,
    pub(crate) wind_stats: [u32; 4],
    /// `[emitted_dyn, capacity, dropped_dyn]` for `PersistentRayPool`.
    pub(crate) dyn_stats: [u32; 3],
    /// Per-`prepare` monotonic epoch for direct-mapped L1 touch/BLAS/material caches.
    prepare_epoch: u64,
    touch_l1: Vec<(u64, AssetId)>,
    static_emit_cache: static_emit::StaticEmitCache,
    /// Persistent `GpuOnly` static+dynamic RayScene pool eliminating per-frame 50k CPU rebuilds.
    persistent: persistent::PersistentRayPool,
    /// Previous frame slot index for cross-slot `ALLOW_UPDATE` TLAS refit.
    last_tlas_slot: Option<usize>,
}

#[inline]
pub(super) fn is_valid_affine(m: Mat4) -> bool {
    m.is_finite() && m.determinant().abs() >= 1e-12
}

pub(super) fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
}

pub(super) fn cached_template(
    cache: &mut HashMap<AssetId, Arc<ClusterTemplate>>,
    id: AssetId,
    mesh: &MeshAsset,
) -> Result<Arc<ClusterTemplate>> {
    if let Some(existing) = cache.get(&id) {
        return Ok(Arc::clone(existing));
    }
    let loaded = Arc::new(ClusterTemplate::from_mesh(mesh)?);
    cache.insert(id, Arc::clone(&loaded));
    Ok(loaded)
}

// Multiple BLAS live in one immutable GPU allocation. Detach only the keys
// that disappeared. Retire the allocation after its last live key leaves.
fn detach<T>(
    bottom: &mut HashMap<AssetId, T>,
    keys: &mut Vec<AssetId>,
    dirty: impl Fn(AssetId) -> bool,
) -> bool {
    keys.retain(|&id| {
        if dirty(id) {
            bottom.remove(&id);
            false
        } else {
            true
        }
    });
    keys.is_empty()
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RayMaterial {
    pub slot: u32,
    pub cutout: bool,
    pub interpreted: bool,
}

pub(crate) struct RayInput<'a> {
    pub wind: crate::RayWind,
    pub scene_origin: glam::DVec3,
    pub surface_edits: u32,
    pub skin: (PipelineHandle, u64),
    pub update_pipes: RayUpdatePipelines,
    pub clas_pipes: ClasPipelines,
    pub blas_pipes: BlasPipelines,
    pub geom_streaming: &'a mut GeometryStreamingSystem,
    pub asset_dag_id: &'a HashMap<AssetId, u32>,
    pub root_table_bda: u64,
    pub stream_table_bda: u64,
    pub cur_tl: u64,
    pub deletions: &'a engine_rhi_vulkan::DeferredDeletionQueue,
    pub materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
}

impl RayScene {
    pub fn primary(&self) -> u64 {
        if self.demand.primary { self.tlas } else { 0 }
    }
    pub fn local(&self) -> u64 {
        if self.demand.local { self.tlas } else { 0 }
    }
    pub fn fixed_opaque_surfaces(&self) -> bool {
        self.fixed_opaque
    }
    pub fn surface(&self) -> u64 {
        if self.demand.surface { self.tlas } else { 0 }
    }
    /// True once `id` has a static BLAS resident in either NV CLAS or standard KHR pools.
    #[inline]
    pub(crate) fn has_static_blas(&self, id: AssetId) -> bool {
        self.bottom.contains_key(&id) || self.khr_pool.has_static(id)
    }
    pub(crate) fn reset(&mut self, demand: crate::config::RayDemand) {
        self.demand = demand;
        self.reads.clear();
        self.wind_stats = [0; 4];
        self.dyn_stats = [0, persistent::RAY_DYN_RESERVED as u32, 0];
        if !demand.any() {
            self.selected_wind.clear();
        }
        self.bindings = 0;
        self.cutouts = 0;
        self.fixed_opaque = false;
        self.tlas = 0;
    }
    /// Consumers that reconstruct a surface, unlike any-hit shadow queries,
    /// read the vertex and material data behind these device addresses.
    pub fn surface_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(crate::RdgBufferId, RdgBufferUsage)>,
    ) {
        for &b in &self.reads {
            buffers.push((rdg.track_buffer(b), RdgBufferUsage::ComputeStorageRead));
        }
    }

    pub(crate) fn retire_meshes(
        &mut self,
        all: bool,
        ids: &HashSet<AssetId>,
        idle_frames: u64,
        retire: u64,
        deferred: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let before = self.touched.len();
        self.touched.retain(|id, when| {
            !all && !ids.contains(id) && self.epoch.saturating_sub(*when) <= idle_frames
        });
        if before == self.touched.len() && !all && ids.is_empty() {
            return;
        }
        self.persistent.invalidate_all();
        self.last_tlas_slot = None;
        let dirty = |id| !self.touched.contains_key(&id);
        self.articulated.retain(|&id, _| !dirty(id));
        self.templates.retain(|&id, _| !dirty(id));
        self.khr_pool.retire(dirty, retire, deferred);
        for (_, shared) in self.shared_wind.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, shared);
        }
        for (_, resident) in self
            .resident
            .extract_if(.., |(meshes, _)| detach(&mut self.bottom, meshes, dirty))
        {
            deferred.push(retire, resident);
        }
        for slot in &mut self.slots {
            slot.wind.retire(dirty, retire, deferred);
            // Skin batches share vertex offsets and are rebuilt as a unit.
            if let Some(batch) = slot
                .skin
                .take_if(|batch| batch.meshes.iter().copied().any(dirty))
            {
                deferred.push(retire, batch);
            }
        }
    }

    pub(crate) fn prepare(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        use engine_rhi::RayTracingBackend;
        // Dispatch to vendor-agnostic standard KHR triangle BLAS path on AMD/Intel/non-CLAS GPUs.
        if !d.supports_cluster_acceleration()
            && d.supports_ray_queries()
            && d.supports_acceleration_structures()
        {
            return self.prepare_standard_khr(d, rdg, snapshot, assets, input);
        }
        let RayInput {
            scene_origin,
            surface_edits,
            skin,
            update_pipes,
            clas_pipes,
            blas_pipes,
            geom_streaming,
            asset_dag_id,
            root_table_bda,
            stream_table_bda,
            cur_tl,
            deletions,
            materials,
            wind,
        } = input;
        let use_wind = wind == crate::RayWind::Near;
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 4096 {
            self.touch_l1.resize(4096, (0, AssetId::INVALID));
        }
        let mut requests = wind::Requests::default();
        let mut wind_rows = Vec::new();
        let binding = |item: crate::RenderItem| Surface {
            material: materials(item.surface().material),
            tint: pack_unorm8x4(item.surface().tint),
            casts: item.geometry().cast_shadow,
        };
        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();

        // 1. Synchronize Per-Page NV CLAS compacted pool with newly installed/evicted `.ndag` pages!
        let _clas_sync = self.clas_pool.sync_pages(
            d,
            rdg,
            geom_streaming,
            clas_pipes,
            &mut slot.resources,
            frame_slot,
            cur_tl,
            deletions,
        )?;

        let mut missing_khr: BTreeSet<AssetId> = BTreeSet::new();
        let mut active_aids: Vec<u32> = Vec::new();
        let mut active_aids_seen: HashSet<u32> = HashSet::new();
        let mut animated = Vec::new();
        // Fast path for already-classified articulated rigid-part actors (e.g., 1,200+ crowd NPCs):
        // skips redundant `AssetRegistry::get` RwLock lookups and hoists surface + prev_model
        // outside the per-bone loop!
        let mut articulated_draws: Vec<(crate::RenderItem, Mat4, Mat4, Surface)> = Vec::new();
        let mut static_placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut placements = Vec::new();
        let origin = scene_origin;
        let cam_world_pos = snapshot.camera.world_pos;
        let matrices = &snapshot.scene.skin_matrices;
        let uploaded = matrices.len().min(crate::GpuSceneCache::MAX_SKIN_MATRICES);
        let previous_model = |item: crate::RenderItem| {
            if item.motion_valid() {
                item.previous_model_at(origin)
            } else {
                item.model_at(origin)
            }
        };
        let previous_base = |item: crate::RenderItem| {
            let skin = item.skin();
            if item.motion_valid() && skin.previous.saturating_add(skin.count) as usize <= uploaded
            {
                skin.previous
            } else {
                skin.offset
            }
        };
        self.static_emit_cache.ensure_sized();
        // Small per-frame assembly cache (8-32 shared assemblies) eliminates hundreds of
        // `AssetRegistry::get` RwLock reads on Zero-Flatten `NaniteAssembly` fleets.
        let mut asm_cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)> = Vec::new();
        let mut last_mat: Option<(MaterialKey, RayMaterial)> = None;
        let resolve_surface =
            |key: MaterialKey,
             tint: u32,
             casts: bool,
             last_mat: &mut Option<(MaterialKey, RayMaterial)>,
             cache: &mut static_emit::StaticEmitCache| {
                let material = if !key.parameters.is_valid() && !key.textures.is_valid() {
                    cache.lookup_material(prep_epoch, key.base, materials)
                } else if let Some((cached_key, cached_mat)) = *last_mat
                    && cached_key == key
                {
                    cached_mat
                } else {
                    let slot = materials(key);
                    *last_mat = Some((key, slot));
                    slot
                };
                Surface {
                    material,
                    tint,
                    casts,
                }
            };
        let mut touch_mesh = |id: AssetId,
                              touch_l1: &mut [(u64, AssetId)],
                              touched: &mut HashMap<AssetId, u64>,
                              bottom: &mut HashMap<AssetId, Blas>,
                              missing_khr: &mut BTreeSet<AssetId>| {
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                touch_l1[idx] = (prep_epoch, id);
                touched.insert(id, self.epoch);
                if let Some(&aid) = asset_dag_id.get(&id) {
                    if active_aids_seen.insert(aid) {
                        active_aids.push(aid);
                    }
                    let expected = Blas {
                        address: DagBlasPool::encode_indirect_blas(aid),
                        data: 0,
                    };
                    bottom.insert(id, expected);
                } else if !bottom.contains_key(&id) {
                    missing_khr.insert(id);
                }
            }
        };
        for item in snapshot.scene.instances() {
            let model = item.model_at(origin);
            let asm_id = item.geometry().assembly;
            if asm_id.is_valid() {
                let assembly =
                    if let Some((_, cached)) = asm_cache.iter().find(|(cid, _)| *cid == asm_id) {
                        cached.clone()
                    } else {
                        let fetched = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id));
                        if asm_cache.len() < 64 {
                            asm_cache.push((asm_id, fetched.clone()));
                        }
                        fetched
                    };
                if let Some(assembly) = assembly {
                    let has_skin = item.skin().count > 0;
                    let is_dynamic = item.dynamic() || has_skin;
                    let prev_m = if is_dynamic {
                        previous_model(item)
                    } else {
                        model
                    };
                    let model_ok = !has_skin && is_valid_affine(model);
                    let tint = item.surface().tint;
                    let casts = item.geometry().cast_shadow;
                    let prev_b = if has_skin { previous_base(item) } else { 0 };
                    for p in &assembly.placements {
                        let Some(part) = assembly.parts.get(p.part_index as usize) else {
                            continue;
                        };
                        let id = part.mesh.id;
                        if !id.is_valid() {
                            continue;
                        }
                        let (part_model, part_prev) =
                            if !has_skin && p.local_transform == Mat4::IDENTITY {
                                if !model_ok {
                                    continue;
                                }
                                (model, prev_m)
                            } else {
                                let bone = |base: u32| {
                                    if p.bone_index >= item.skin().count {
                                        return Mat4::IDENTITY;
                                    }
                                    matrices
                                        .get(base.saturating_add(p.bone_index) as usize)
                                        .copied()
                                        .unwrap_or(Mat4::IDENTITY)
                                };
                                let m = model * bone(item.skin().offset) * p.local_transform;
                                if !is_valid_affine(m) {
                                    continue;
                                }
                                let pm = if is_dynamic {
                                    prev_m * bone(prev_b) * p.local_transform
                                } else {
                                    m
                                };
                                (m, pm)
                            };
                        touch_mesh(
                            id,
                            &mut self.touch_l1,
                            &mut self.touched,
                            &mut self.bottom,
                            &mut missing_khr,
                        );
                        let part_tint = pack_unorm8x4(std::array::from_fn(|i| tint[i] * p.tint[i]));
                        let surface = Surface {
                            material: self.static_emit_cache.lookup_material(
                                prep_epoch,
                                part.material.id,
                                materials,
                            ),
                            tint: part_tint,
                            casts,
                        };
                        if is_dynamic {
                            placements.push((id, part_model, part_prev, surface));
                        } else {
                            static_placements.push((id, part_model, surface));
                        }
                    }
                }
            } else if item.skin().count > 0
                && !item.geometry().wind
                && item.skin().offset as usize + item.skin().count as usize <= uploaded
                && is_valid_affine(model)
            {
                let id = item.geometry().mesh.id;
                if let Some(parts) = self.articulated.get(&id)
                    && !parts.is_empty()
                {
                    let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
                    let entry = self.touch_l1[idx];
                    if entry.0 != prep_epoch || entry.1 != id {
                        self.touch_l1[idx] = (prep_epoch, id);
                        self.touched.insert(id, self.epoch);
                    }
                    let surface = resolve_surface(
                        item.surface().material,
                        pack_unorm8x4(item.surface().tint),
                        item.geometry().cast_shadow,
                        &mut last_mat,
                        &mut self.static_emit_cache,
                    );
                    articulated_draws.push((item, model, previous_model(item), surface));
                } else if let Some(mesh) = assets.get(item.geometry().mesh)
                    && !mesh.indices.is_empty()
                    && mesh.joints.len() == mesh.positions.len()
                    && mesh.weights.len() == mesh.positions.len()
                {
                    animated.push((item, mesh));
                }
            } else if use_wind
                && item.geometry().wind
                && item.skin().count > 0
                && item.skin().offset.saturating_add(item.skin().count) as usize <= uploaded
                && is_valid_affine(model)
                && (item.model_at(cam_world_pos).w_axis.truncate().length() < wind::OUTER)
            {
                let id = item.geometry().mesh.id;
                let cam_dist = item.model_at(cam_world_pos).w_axis.truncate().length();
                requests.observe(
                    id,
                    item.skin().offset,
                    previous_base(item),
                    item.skin().count,
                    cam_dist,
                );
                let surface = resolve_surface(
                    item.surface().material,
                    pack_unorm8x4(item.surface().tint),
                    item.geometry().cast_shadow,
                    &mut last_mat,
                    &mut self.static_emit_cache,
                );
                wind_rows.push((id, item.skin().offset, model, previous_model(item), surface));
            } else {
                let id = item.geometry().mesh.id;
                if !id.is_valid() || !is_valid_affine(model) {
                    continue;
                }
                touch_mesh(
                    id,
                    &mut self.touch_l1,
                    &mut self.touched,
                    &mut self.bottom,
                    &mut missing_khr,
                );
                let surface = resolve_surface(
                    item.surface().material,
                    pack_unorm8x4(item.surface().tint),
                    item.geometry().cast_shadow,
                    &mut last_mat,
                    &mut self.static_emit_cache,
                );
                if item.dynamic() {
                    placements.push((id, model, previous_model(item), surface));
                } else {
                    static_placements.push((id, model, surface));
                }
            }
        }
        for &(id, ..) in &wind_rows {
            touch_mesh(
                id,
                &mut self.touch_l1,
                &mut self.touched,
                &mut self.bottom,
                &mut missing_khr,
            );
        }
        let mut classify = BTreeSet::new();
        for (item, _) in &animated {
            let id = item.geometry().mesh.id;
            self.touched.insert(id, self.epoch);
            if !self.articulated.contains_key(&id) {
                classify.insert(id);
            }
        }
        // Static & HLOD pages directly feed MegaGeometry Cluster-BLAS (HLOD proxy pages now
        // live in `.ndag` with `PROXY_HLOD | DAG_ELIGIBLE`, collapsing distant tiles into 1 BLAS!).
        let blocks = &snapshot.scene.static_frame;
        let wind_bases = blocks.valid_wind(uploaded).filter(|_| use_wind);
        let wind_base = wind_bases.map(|(base, _)| base);
        if let Some((base, previous)) = wind_bases {
            let cam = snapshot.camera.world_pos;
            for p in blocks
                .pages
                .iter()
                .chain(&blocks.fast_geo_pages)
                .filter(|p| p.wind)
            {
                let max_d = f64::from(p.radius + wind::OUTER);
                if (p.center - cam).length_squared() >= max_d * max_d {
                    continue;
                }
                let delta = (p.origin - cam).as_vec3();
                for r in p.rows.iter().filter(|r| r.wind_offset != u32::MAX) {
                    let pos = glam::Vec3::new(r.model[0][3], r.model[1][3], r.model[2][3]) + delta;
                    requests.observe(
                        p.mesh,
                        base + r.wind_offset,
                        previous + r.wind_offset,
                        engine_assets::FOLIAGE_BONE_COUNT as u32,
                        pos.length(),
                    );
                }
            }
        }
        for page in blocks
            .pages
            .iter()
            .chain(&blocks.fast_geo_pages)
            .chain(&blocks.prewarm)
        {
            touch_mesh(
                page.mesh,
                &mut self.touch_l1,
                &mut self.touched,
                &mut self.bottom,
                &mut missing_khr,
            );
        }

        // 2. Build compacted `.ndag` Cluster-BLASes on GPU for any dirty assets (0 dispatches when steady!).
        let dag_blas_rebuilt = self.dag_blas.sync_assets(
            d,
            rdg,
            geom_streaming,
            &self.clas_pool,
            &active_aids,
            root_table_bda,
            stream_table_bda,
            blas_pipes,
            &mut slot.resources,
            frame_slot,
            cur_tl,
            deletions,
        )?;

        // 3. Build standard KHR BLASes ONLY for rare non-DAG static meshes (e.g. `WATER` quads).
        let mut khr_builds = Vec::new();
        for id in missing_khr {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                continue;
            };
            if let Some(blas) = self
                .khr_pool
                .ensure_static(d, id, &mesh, true, &mut khr_builds)?
            {
                self.bottom.insert(id, blas);
            }
        }
        for build in khr_builds {
            rdg.add_system(
                "RaySceneBuildNonDagKhrBLAS",
                RdgQueue::AsyncCompute,
                vec![],
                vec![],
                GpuCommand::acceleration(build),
                true,
            );
        }

        // 4. Articulated rigid-part shells (temporary until Phase 4 moves skinned actors to `.ndag`).
        if !classify.is_empty() {
            let mut input = GeometryInput::default();
            let mut attributes = Vec::new();
            let mut ids = Vec::new();
            let mut pending = Vec::new();
            for id in classify {
                let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                    continue;
                };
                let Some(parts) = ClusterTemplate::rigid_parts(&mesh)? else {
                    self.articulated.insert(id, Vec::new());
                    continue;
                };
                let mut bones = Vec::with_capacity(parts.len());
                for (joint, template) in parts {
                    template.append(&mesh, &mut input);
                    append_attributes(&template, &mesh, &mut attributes);
                    bones.push(joint);
                }
                pending.push((id, bones));
            }
            if !input.mesh_counts.is_empty() {
                let (resident, builds) =
                    Batch::compile(d, &mut slot.resources, &input, &attributes, None)?;
                let mut addresses = resident.addresses();
                for (id, bones) in pending {
                    self.articulated
                        .insert(id, bones.into_iter().zip(&mut addresses).collect());
                    ids.push(id);
                }
                debug_assert_eq!(addresses.len(), 0);
                drop(addresses);
                for (name, build) in [
                    "MegaGeometryCompileTemplates",
                    "MegaGeometryInstantiateCLAS",
                    "MegaGeometryBuildBLAS",
                ]
                .into_iter()
                .zip(builds)
                {
                    rdg.add_system(
                        name,
                        RdgQueue::AsyncCompute,
                        vec![],
                        vec![],
                        GpuCommand::acceleration(build),
                        true,
                    );
                }
                self.resident.push((ids, resident));
            }
        }
        let wind_map = slot.wind.record(
            wind::Context {
                device: d,
                graph: rdg,
                assets,
                input: &RayInput {
                    wind,
                    scene_origin,
                    surface_edits,
                    skin,
                    update_pipes,
                    clas_pipes,
                    blas_pipes,
                    geom_streaming,
                    asset_dag_id,
                    root_table_bda,
                    stream_table_bda,
                    cur_tl,
                    deletions,
                    materials,
                },
                templates: &mut self.templates,
                shared_assets: &mut self.shared_wind,
                slot_resources: &mut slot.resources,
                scratch_pool: &mut slot.wind_scratch,
                epoch: self.epoch,
                reads: &mut self.reads,
                stats: &mut self.wind_stats,
            },
            requests,
            &mut self.selected_wind,
        )?;
        self.persistent.begin_frame(scene_origin);
        for (id, offset, model, previous, surface) in wind_rows {
            let pose = wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        // Dynamic & ECS placements write into `[0..RAY_DYN_RESERVED)`.
        // Sort dynamic actors & vehicles nearest-to-camera first and emit articulated/skinned
        // characters ahead of distant traffic so near-camera characters NEVER lose shadows or
        // reflections even under extreme crowd stress tests.
        let cam_in_origin = (cam_world_pos - origin).as_vec3();
        let dist2 = |m: &Mat4| (m.w_axis.truncate() - cam_in_origin).length_squared();
        articulated_draws.sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        placements.sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        static_placements.sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));

        // Fast path for pre-classified articulated rigid-part actors (hoisted surface + prev_model,
        // zero per-bone HashMap lookups or AssetRegistry RwLock reads!).
        for (item, model, prev_m, surface) in articulated_draws {
            let mesh_id = item.geometry().mesh.id;
            let Some(parts) = self.articulated.get(&mesh_id) else {
                continue;
            };
            let skin = item.skin();
            let start = skin.offset as usize;
            let palette = &matrices[start..start + skin.count as usize];
            let prev_b = previous_base(item);
            if !instance_parts(parts, model, palette, &mut |part_m, b, joint| {
                let previous = prev_m * matrices[(prev_b + joint) as usize];
                self.persistent
                    .emit_dynamic_animated(part_m, previous, b, surface);
            }) && let Some(mesh) = assets.get(item.geometry().mesh)
            {
                animated.push((item, mesh));
            }
        }
        // Rigid shells newly classified this frame share one immutable geometry allocation across
        // actors and frames. The TLAS uses exactly the palette uploaded for raster.
        animated.retain(|(item, _)| {
            let Some(parts) = self.articulated.get(&item.geometry().mesh.id) else {
                return true;
            };
            let skin = item.skin();
            let start = skin.offset as usize;
            let palette = &matrices[start..start + skin.count as usize];
            let surf = binding(*item);
            let prev_m = previous_model(*item);
            let prev_b = previous_base(*item);
            !instance_parts(
                parts,
                item.model_at(origin),
                palette,
                &mut |model, b, joint| {
                    let previous = prev_m * matrices[(prev_b + joint) as usize];
                    self.persistent
                        .emit_dynamic_animated(model, previous, b, surf);
                },
            )
        });
        if !animated.is_empty() {
            // Keep the batch ordering independent of entity iteration order for `SkinnedBatch::matches`.
            animated.sort_by_key(|(item, _)| item.geometry().mesh.id);
            let poses = animated
                .iter()
                .map(|(i, m)| Pose {
                    id: i.geometry().mesh.id,
                    mesh: m,
                    range: [i.skin().offset, i.skin().count],
                    previous: previous_base(*i),
                    strength: 1.,
                })
                .collect::<Vec<_>>();
            let changed = slot.skin.as_ref().is_none_or(|b| !b.matches(&poses));
            if changed {
                slot.skin = Some(SkinnedBatch::new(d, &poses, &mut self.templates)?);
            }
            let batch = slot.skin.as_mut().unwrap();
            batch.record(rdg, &poses, skin, changed, &mut self.reads)?;
            let mut order: Vec<_> = animated.iter().zip(batch.resident.addresses()).collect();
            order.sort_unstable_by(|((a, _), _), ((b, _), _)| {
                dist2(&a.model_at(origin)).total_cmp(&dist2(&b.model_at(origin)))
            });
            for ((item, _), blas) in order {
                self.persistent.emit_dynamic_animated(
                    item.model_at(origin),
                    previous_model(*item),
                    blas,
                    binding(*item),
                );
            }
        }
        for (id, model, previous, surface) in placements {
            if let Some(blas) = self
                .static_emit_cache
                .lookup_blas(prep_epoch, id, &self.bottom)
            {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for (id, model, surface) in static_placements {
            if let Some(blas) = self
                .static_emit_cache
                .lookup_blas(prep_epoch, id, &self.bottom)
            {
                self.persistent.emit_dynamic(model, blas, surface);
            }
        }
        let (static_topology_changed, static_wind_hits) = self.persistent.sync_static_pages(
            blocks,
            &self.bottom,
            &wind_map,
            wind_base,
            materials,
            surface_edits,
            prep_epoch,
            &mut self.static_emit_cache,
        )?;
        self.wind_stats[2] += static_wind_hits;
        self.dyn_stats = self.persistent.dyn_stats();
        let dag_table = self
            .dag_blas
            .table_handle()
            .map(|h| (self.dag_blas.table_bda(), h, dag_blas::DAG_CLOD_TIERS));
        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            update_pipes,
            static_topology_changed || dag_blas_rebuilt,
            dag_table,
            cam_in_origin,
        )?;
        self.bindings = prepared_gpu.bindings_bda;
        self.fixed_opaque = prepared_gpu.fixed_opaque;
        self.cutouts = if prepared_gpu.needs_coverage {
            prepared_gpu.bindings_bda
        } else {
            0
        };
        self.reads.push(prepared_gpu.bindings_handle);
        self.reads.extend(geom_streaming.root_bank_handles());
        self.reads.extend(geom_streaming.stream_bank_handles_live());
        self.reads.extend(self.khr_pool.handles());
        for (_, batch) in &self.resident {
            self.reads.extend(batch.handles());
        }
        if let Some(frame) = rdg.resources_mut() {
            let site =
                engine_rhi::ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            slot.resources.declare(frame, site)?;
            slot.wind_scratch.declare(frame, site)?;
            self.clas_pool.declare(frame, site)?;
            self.dag_blas.declare(frame, site)?;
            self.khr_pool.declare(frame, site)?;
            for (_, resident) in &self.resident {
                resident.declare(frame, site)?;
            }
        }
        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        let mut tlas_deps = vec![(compact_id, RdgBufferUsage::AccelerationInput)];
        for h in self.dag_blas.slab_handles() {
            tlas_deps.push((rdg.track_buffer(h), RdgBufferUsage::AccelerationInput));
        }
        rdg.add_system(
            "MegaGeometryBuildTLAS",
            RdgQueue::AsyncCompute,
            vec![],
            tlas_deps,
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(frame_slot);
        Ok(())
    }
}
