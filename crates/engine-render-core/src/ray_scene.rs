//! Unified MegaGeometry RayScene (`ray_scene.rs`).
//!
//! All static meshes (including small props, voxel trees, and HLOD proxies) share `.ndag`
//! Per-Page CLAS + GPU-driven 3-tier CLOD Cluster-BLAS (`DagBlasPool`), while all skinned
//! characters (including `UAFMass` aliased crowds) and near-field wind foliage share ONE unified
//! `.ndag` GPU deformation pipeline (`DeformedMegaPool`) with 1 TLAS instance per actor.

mod dag_blas;
mod deformed_mega;
mod khr_blas;
mod persistent;
mod static_emit;
mod surfaces;
#[cfg(test)]
mod tests;

pub(crate) use dag_blas::BlasPipelines;
pub(crate) use deformed_mega::DeformPipelines;
pub use khr_blas::KhrBlasPool;
pub(crate) use persistent::RayUpdatePipelines;

use crate::geometry_streaming::{ClasPagePool, ClasPipelines, GeometryStreamingSystem};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use dag_blas::DagBlasPool;
use deformed_mega::{
    DeformedFramePlan, DeformedMegaPool, SKIN_MAX_DIST_M, SKIN_NEAR_DIST_M, WIND_OUTER_M,
    WindRequests,
};
use engine_assets::{AssetRegistry, MaterialKey, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::BufferHandle;
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};
use surfaces::{Blas, Surface};

#[derive(Default)]
struct Slot {
    top: Option<RayTopLevel>,
    resources: BuildResources,
}

#[derive(Default)]
pub struct RayScene {
    slots: [Slot; MAX_FRAMES_IN_FLIGHT],
    bottom: HashMap<AssetId, Blas>,
    /// Per-Page NV CLAS & Template compacted pool synchronized 1:1 with `GeometryStreamingSystem`.
    clas_pool: ClasPagePool,
    /// GPU-driven 3-tier CLOD `.ndag` Cluster-BLAS compacted pool (`row.batch == 0` zero-copy hits).
    dag_blas: DagBlasPool,
    /// Unified GPU-driven skinned & wind MegaGeometry pool (1 TLAS instance per actor/pose!).
    deformed: DeformedMegaPool,
    /// Standard KHR triangle BLAS cache (non-DAG meshes like water on NV, all meshes on KHR GPUs).
    khr_pool: khr_blas::KhrBlasPool,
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
    pub(crate) wind_stats: [u32; 3],
    /// `[emitted_dyn, capacity, dropped_dyn]` for `PersistentRayPool`.
    pub(crate) dyn_stats: [u32; 3],
    /// Per-`prepare` monotonic epoch for direct-mapped L1 touch/BLAS/material caches.
    prepare_epoch: u64,
    touch_l1: Vec<(u64, AssetId)>,
    static_emit_cache: static_emit::StaticEmitCache,
    /// Persistent `GpuOnly` static+dynamic RayScene pool eliminating per-frame 50k CPU rebuilds.
    persistent: persistent::PersistentRayPool,
    /// Persistent in-place `VK_NV_partitioned_acceleration_structure` (128m spatial partitions + global).
    ptlas: Option<PtlasTopLevel>,
    /// Previous frame slot index for cross-slot `ALLOW_UPDATE` KHR TLAS refit fallback.
    last_tlas_slot: Option<usize>,
}

pub(crate) fn force_khr_ray() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var("NRE_FORCE_KHR_RAY")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

pub(crate) fn disable_ptlas() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var("NRE_DISABLE_PTLAS")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

#[inline]
pub(super) fn is_valid_affine(m: Mat4) -> bool {
    m.is_finite() && m.determinant().abs() >= 1e-12
}

pub(super) fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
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
    pub skins_buf: (BufferHandle, u64),
    pub update_pipes: RayUpdatePipelines,
    pub clas_pipes: ClasPipelines,
    pub blas_pipes: BlasPipelines,
    pub deform_pipes: DeformPipelines,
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
        self.wind_stats = [0; 3];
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
        self.bottom.retain(|&id, _| !dirty(id));
        self.khr_pool.retire(dirty, retire, deferred);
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
        let force_khr = force_khr_ray();
        let disable_ptlas = disable_ptlas();
        // Dispatch to vendor-agnostic standard KHR triangle BLAS path on AMD/Intel/non-CLAS GPUs
        // (or when `NRE_FORCE_KHR_RAY=1` is set for deterministic fallback testing).
        if (force_khr || !d.supports_cluster_acceleration())
            && d.supports_ray_queries()
            && d.supports_acceleration_structures()
        {
            return self.prepare_standard_khr(d, rdg, snapshot, assets, input);
        }
        let RayInput {
            scene_origin,
            surface_edits,
            skins_buf,
            update_pipes,
            clas_pipes,
            blas_pipes,
            deform_pipes,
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

        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();

        // 1. Synchronize Per-Page NV CLAS & Template compacted pool with `.ndag` pages!
        self.clas_pool.sync_pages(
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
        let mut wind_requests = WindRequests::default();
        let mut wind_rows = Vec::new();
        // Skinned actors routed directly to unified `.ndag` `DeformedMegaPool` (1 TLAS instance each!).
        // `(id, aid, skin_offset, prev_skin_offset, skin_count, clod_tier, dist2, model, prev_model, surface)`
        #[allow(clippy::type_complexity)]
        let mut skinned_draws: Vec<(
            AssetId,
            u32,
            u32,
            u32,
            u32,
            u8,
            f32,
            Mat4,
            Mat4,
            Surface,
        )> = Vec::new();
        let mut static_placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut placements = Vec::new();

        let origin = scene_origin;
        let cam_world_pos = snapshot.camera.world_pos;
        let cam_in_origin = (cam_world_pos - origin).as_vec3();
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
                    bottom.insert(
                        id,
                        Blas {
                            address: DagBlasPool::encode_indirect_blas(aid),
                            data: 0,
                        },
                    );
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
                if !id.is_valid() {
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
                let d2 = (model.w_axis.truncate() - cam_in_origin).length_squared();
                if let Some(&aid) = asset_dag_id.get(&id)
                    && d2 < SKIN_MAX_DIST_M * SKIN_MAX_DIST_M
                {
                    let tier = u8::from(d2 >= SKIN_NEAR_DIST_M * SKIN_NEAR_DIST_M);
                    skinned_draws.push((
                        id,
                        aid,
                        item.skin().offset,
                        previous_base(item),
                        item.skin().count,
                        tier,
                        d2,
                        model,
                        previous_model(item),
                        surface,
                    ));
                } else {
                    placements.push((id, model, previous_model(item), surface));
                }
            } else if use_wind
                && item.geometry().wind
                && item.skin().count > 0
                && item.skin().offset.saturating_add(item.skin().count) as usize <= uploaded
                && is_valid_affine(model)
                && (model.w_axis.truncate() - cam_in_origin).length() < WIND_OUTER_M
            {
                let id = item.geometry().mesh.id;
                let cam_dist = (model.w_axis.truncate() - cam_in_origin).length();
                wind_requests.observe(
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
                let max_d = f64::from(p.radius + WIND_OUTER_M);
                if (p.center - cam).length_squared() >= max_d * max_d {
                    continue;
                }
                let delta = (p.origin - cam).as_vec3();
                for r in p.rows.iter().filter(|r| r.wind_offset != u32::MAX) {
                    let pos = glam::Vec3::new(r.model[0][3], r.model[1][3], r.model[2][3]) + delta;
                    wind_requests.observe(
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

        // 2. Build compacted 3-tier `.ndag` Cluster-BLASes on GPU for any dirty static assets.
        let dag_blas_rebuilt = self.dag_blas.sync_assets(
            d,
            rdg,
            geom_streaming,
            &self.clas_pool,
            &active_aids,
            root_table_bda,
            stream_table_bda,
            blas_pipes,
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

        // 4. Plan unified GPU deformed poses (prioritizing near-field wind & near actors first,
        //    then coarse RootPage mid/far actors, deduplicating aliased UAFMass & wind slices!).
        skinned_draws.sort_unstable_by(|a, b| a.6.total_cmp(&b.6));
        let mut deform_plan = DeformedFramePlan::new();
        let chosen_wind = wind_requests.select(asset_dag_id, geom_streaming, &mut self.selected_wind);
        let mut wind_pose_keys: Vec<(AssetId, u32, u32)> = Vec::with_capacity(chosen_wind.len());
        for (id, aid, off, prev, cnt, strength) in chosen_wind {
            if let Some(pslot) =
                deform_plan.request_pose(geom_streaming, aid, off, prev, cnt, strength, 0, true)
            {
                wind_pose_keys.push((id, off, pslot));
            }
        }
        let mut skinned_pose_slots: Vec<Option<u32>> = Vec::with_capacity(skinned_draws.len());
        for &(_, aid, skin_off, prev_off, skin_cnt, tier, ..) in &skinned_draws {
            let pslot = deform_plan.request_pose(
                geom_streaming,
                aid,
                skin_off,
                prev_off,
                skin_cnt,
                1.0,
                tier,
                false,
            );
            skinned_pose_slots.push(pslot);
        }
        self.wind_stats[0] = deform_plan.wind_poses;
        self.wind_stats[1] = deform_plan.wind_est_tris;

        let pose_headers_base_bda = self.deformed.prepare_slot_headers(
            d,
            frame_slot,
            &deform_plan,
            cur_tl,
            deletions,
        )?;
        let deform_out = self.deformed.record(
            d,
            rdg,
            geom_streaming,
            &self.clas_pool,
            &deform_plan,
            frame_slot,
            root_table_bda,
            stream_table_bda,
            skins_buf,
            deform_pipes,
        )?;
        let mut wind_map: HashMap<(AssetId, u32), Blas> =
            HashMap::with_capacity(wind_pose_keys.len());
        if let Some(base_bda) = pose_headers_base_bda {
            for (id, off, pslot) in wind_pose_keys {
                wind_map.insert(
                    (id, off),
                    Blas {
                        address: DeformedMegaPool::encode_indirect_blas(pslot),
                        data: DeformedMegaPool::pose_header_bda(base_bda, pslot),
                    },
                );
            }
        }

        // 5. Emit dynamic instances nearest-to-camera first (1 TLAS instance per skinned character!).
        self.persistent.begin_frame(scene_origin);
        for (id, offset, model, previous, surface) in wind_rows {
            let pose = wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for ((id, _, _, _, _, _, _, model, prev_m, surface), pose_slot) in
            skinned_draws.into_iter().zip(skinned_pose_slots)
        {
            let blas = if let (Some(pslot), Some(base_bda)) = (pose_slot, pose_headers_base_bda) {
                Some(Blas {
                    address: DeformedMegaPool::encode_indirect_blas(pslot),
                    data: DeformedMegaPool::pose_header_bda(base_bda, pslot),
                })
            } else {
                self.static_emit_cache
                    .lookup_blas(prep_epoch, id, &self.bottom)
            };
            if let Some(blas) = blas {
                self.persistent
                    .emit_dynamic_animated(model, prev_m, blas, surface);
            }
        }
        let dist2 = |m: &Mat4| (m.w_axis.truncate() - cam_in_origin).length_squared();
        placements.sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        static_placements.sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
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
        let deform_table = deform_out
            .as_ref()
            .map(|o| (o.blas_table_bda, o.blas_table_handle));

        let use_ptlas = !disable_ptlas && d.supports_partitioned_acceleration();
        if use_ptlas {
            let prepared = self.persistent.flush_to_ptlas(
                d,
                rdg,
                frame_slot,
                update_pipes,
                dag_blas_rebuilt,
                dag_table,
                deform_table,
                cam_in_origin,
            )?;
            self.bindings = prepared.bindings_bda;
            self.fixed_opaque = prepared.fixed_opaque;
            self.cutouts = if prepared.needs_coverage {
                prepared.bindings_bda
            } else {
                0
            };
            self.reads.push(prepared.bindings_handle);
            self.reads.extend(geom_streaming.root_bank_handles());
            self.reads.extend(geom_streaming.stream_bank_handles_live());
            self.reads.extend(self.khr_pool.handles());
            if let Some(out) = &deform_out {
                self.reads.extend(out.read_handles);
            }
            let (build, _did_incremental) = PtlasTopLevel::prepare_indirect(
                d,
                &mut self.ptlas,
                prepared.config,
                prepared.cmds_bda,
                std::mem::size_of::<PtlasIndirectCommand>() as u64,
                prepared.count_bda,
                prepared.force_rebuild,
                deletions,
                cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
            )?;
            if let Some(frame) = rdg.resources_mut() {
                let site =
                    engine_rhi::ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
                slot.resources.declare(frame, site)?;
                self.clas_pool.declare(frame, site)?;
                self.dag_blas.declare(frame, site)?;
                self.khr_pool.declare(frame, site)?;
                if let Some(ptlas) = &self.ptlas {
                    ptlas.declare(frame, site, true)?;
                }
            }
            let mut ptlas_deps = vec![
                (
                    rdg.track_buffer(prepared.cmds_handle),
                    RdgBufferUsage::AccelerationInput,
                ),
                (
                    rdg.track_buffer(prepared.writes_handle),
                    RdgBufferUsage::AccelerationInput,
                ),
            ];
            for h in self.dag_blas.slab_handles() {
                ptlas_deps.push((rdg.track_buffer(h), RdgBufferUsage::AccelerationInput));
            }
            if let Some(out) = &deform_out {
                ptlas_deps.push((
                    rdg.track_buffer(out.blas_storage_handle),
                    RdgBufferUsage::AccelerationInput,
                ));
            }
            rdg.add_system(
                "MegaGeometryBuildPTLAS",
                RdgQueue::AsyncCompute,
                vec![],
                ptlas_deps,
                GpuCommand::acceleration(build),
                true,
            );
            self.tlas = self.ptlas.as_ref().unwrap().address;
            self.last_tlas_slot = None;
            return Ok(());
        }

        // Vulkan KHR TLAS `UPDATE` forbids changing `accelerationStructureReference` across frames;
        // `DeformedMegaPool` ping-pongs its implicit BLAS buffer per flight slot, so force a full
        // TLAS rebuild whenever deformed poses are present on the non-PTLAS fallback path.
        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            update_pipes,
            static_topology_changed || dag_blas_rebuilt || deform_out.is_some(),
            dag_table,
            deform_table,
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
        if let Some(out) = &deform_out {
            self.reads.extend(out.read_handles);
        }
        if let Some(frame) = rdg.resources_mut() {
            let site =
                engine_rhi::ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            slot.resources.declare(frame, site)?;
            self.clas_pool.declare(frame, site)?;
            self.dag_blas.declare(frame, site)?;
            self.khr_pool.declare(frame, site)?;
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
        if let Some(out) = &deform_out {
            tlas_deps.push((
                rdg.track_buffer(out.blas_storage_handle),
                RdgBufferUsage::AccelerationInput,
            ));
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
