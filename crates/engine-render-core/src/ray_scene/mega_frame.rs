//! NV MegaGeometry frame orchestration: instance collection, BLAS/deform planning, and PTLAS/TLAS emission.

use super::dag_blas::{DAG_CLOD_TIERS, DagBlasPool};
use super::deformed_mega::{
    DeformedFramePlan, DeformedMegaPool, SKIN_MAX_DIST_M, SKIN_NEAR_DIST_M, WIND_OUTER_M,
    WindRequests,
};
use super::surfaces::{Blas, Surface};
use super::{RayInput, RayMaterial, RayScene, is_valid_affine, static_emit};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use engine_assets::{AssetRegistry, MaterialKey, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::RayTracingBackend;
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

#[allow(clippy::type_complexity)]
struct CollectedMegaFrame {
    missing_khr: BTreeSet<AssetId>,
    active_aids: Vec<u32>,
    wind_requests: WindRequests,
    wind_rows: Vec<(AssetId, u32, Mat4, Mat4, Surface)>,
    skinned_draws: Vec<(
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
    )>,
    static_placements: Vec<(AssetId, Mat4, Surface)>,
    placements: Vec<(AssetId, Mat4, Mat4, Surface)>,
    wind_base: Option<u32>,
}

impl RayScene {
    pub(super) fn prepare_mega_geometry(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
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
            ray_backend,
        } = input;
        let use_wind = wind == crate::RayWind::Near;
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 4096 {
            self.touch_l1.resize(4096, (0, AssetId::INVALID));
        }

        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        self.slots[frame_slot].resources = BuildResources::default();

        // 1. Synchronize Per-Page NV CLAS & Template compacted pool with `.ndag` pages.
        self.clas_pool.sync_pages(
            d,
            rdg,
            geom_streaming,
            clas_pipes,
            &mut self.slots[frame_slot].resources,
            frame_slot,
            cur_tl,
            deletions,
        )?;

        let cam_in_origin = (snapshot.camera.world_pos - scene_origin).as_vec3();
        let mut collected = self.collect_mega_instances(
            snapshot,
            assets,
            scene_origin,
            cam_in_origin,
            prep_epoch,
            use_wind,
            asset_dag_id,
            materials,
        );

        // 2. Build compacted 3-tier `.ndag` Cluster-BLASes on GPU for any dirty static assets.
        let dag_blas_rebuilt = self.dag_blas.sync_assets(
            d,
            rdg,
            geom_streaming,
            &self.clas_pool,
            &collected.active_aids,
            root_table_bda,
            stream_table_bda,
            blas_pipes,
            frame_slot,
            cur_tl,
            deletions,
        )?;

        // 3. Build standard KHR BLASes ONLY for rare non-DAG static meshes (e.g. `WATER` quads).
        let mut khr_builds = Vec::new();
        for id in collected.missing_khr {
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

        // 4. Plan & record unified GPU deformed poses (near-field wind + skinned actors).
        collected
            .skinned_draws
            .sort_unstable_by(|a, b| a.6.total_cmp(&b.6));
        let mut deform_plan = DeformedFramePlan::new();
        let chosen_wind =
            collected
                .wind_requests
                .select(asset_dag_id, geom_streaming, &mut self.selected_wind);
        let mut wind_pose_keys: Vec<(AssetId, u32, u32)> = Vec::with_capacity(chosen_wind.len());
        for (id, aid, off, prev, cnt, strength) in chosen_wind {
            if let Some(pslot) =
                deform_plan.request_pose(geom_streaming, aid, off, prev, cnt, strength, 0, true)
            {
                wind_pose_keys.push((id, off, pslot));
            }
        }
        let mut skinned_pose_slots: Vec<Option<u32>> =
            Vec::with_capacity(collected.skinned_draws.len());
        for &(_, aid, skin_off, prev_off, skin_cnt, tier, ..) in &collected.skinned_draws {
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

        let pose_headers_base_bda =
            self.deformed
                .prepare_slot_headers(d, frame_slot, &deform_plan, cur_tl, deletions)?;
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

        // 5. Emit dynamic instances nearest-to-camera first & sync persistent static pages.
        self.persistent.begin_frame(scene_origin);
        for (id, offset, model, previous, surface) in collected.wind_rows {
            let pose = wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for ((id, _, _, _, _, _, _, model, prev_m, surface), pose_slot) in
            collected.skinned_draws.into_iter().zip(skinned_pose_slots)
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
        collected
            .placements
            .sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        collected
            .static_placements
            .sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        for (id, model, previous, surface) in collected.placements {
            if let Some(blas) = self
                .static_emit_cache
                .lookup_blas(prep_epoch, id, &self.bottom)
            {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for (id, model, surface) in collected.static_placements {
            if let Some(blas) = self
                .static_emit_cache
                .lookup_blas(prep_epoch, id, &self.bottom)
            {
                self.persistent.emit_dynamic(model, blas, surface);
            }
        }

        let (static_topology_changed, static_wind_hits) = self.persistent.sync_static_pages(
            &snapshot.scene.static_frame,
            &self.bottom,
            &wind_map,
            collected.wind_base,
            materials,
            surface_edits,
            prep_epoch,
            &mut self.static_emit_cache,
        )?;
        self.wind_stats[2] += static_wind_hits;
        self.dyn_stats = self.persistent.dyn_stats();

        let use_ptlas = ray_backend != crate::RayAccelBackend::KhrTlas
            && d.supports_partitioned_acceleration();
        if use_ptlas {
            self.emit_mega_ptlas(
                d,
                rdg,
                geom_streaming,
                frame_slot,
                update_pipes,
                dag_blas_rebuilt,
                deform_out.as_ref(),
                cam_in_origin,
                cur_tl,
                deletions,
            )
        } else {
            self.emit_mega_khr_tlas(
                d,
                rdg,
                geom_streaming,
                frame_slot,
                update_pipes,
                static_topology_changed || dag_blas_rebuilt || deform_out.is_some(),
                deform_out.as_ref(),
                cam_in_origin,
                cur_tl,
                deletions,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_mega_instances(
        &mut self,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        origin: glam::DVec3,
        cam_in_origin: glam::Vec3,
        prep_epoch: u64,
        use_wind: bool,
        asset_dag_id: &HashMap<AssetId, u32>,
        materials: &dyn Fn(MaterialKey) -> RayMaterial,
    ) -> CollectedMegaFrame {
        let mut missing_khr: BTreeSet<AssetId> = BTreeSet::new();
        let mut active_aids: Vec<u32> = Vec::new();
        let mut active_aids_seen: HashSet<u32> = HashSet::new();
        let mut wind_requests = WindRequests::default();
        let mut wind_rows = Vec::new();
        let mut skinned_draws = Vec::new();
        let mut static_placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut placements = Vec::new();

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
        let epoch = self.epoch;
        let mut touch_mesh = |id: AssetId,
                              touch_l1: &mut [(u64, AssetId)],
                              touched: &mut HashMap<AssetId, u64>,
                              bottom: &mut HashMap<AssetId, Blas>,
                              missing_khr: &mut BTreeSet<AssetId>| {
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                touch_l1[idx] = (prep_epoch, id);
                touched.insert(id, epoch);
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
            {
                let d2 = (model.w_axis.truncate() - cam_in_origin).length_squared();
                if d2 < WIND_OUTER_M * WIND_OUTER_M {
                    let id = item.geometry().mesh.id;
                    let cam_dist = d2.sqrt();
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
                }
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

        CollectedMegaFrame {
            missing_khr,
            active_aids,
            wind_requests,
            wind_rows,
            skinned_draws,
            static_placements,
            placements,
            wind_base,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_mega_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        update_pipes: super::RayUpdatePipelines,
        dag_blas_rebuilt: bool,
        deform_out: Option<&super::deformed_mega::DeformedRecordOutput>,
        cam_in_origin: glam::Vec3,
        cur_tl: u64,
        deletions: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) -> Result<()> {
        let dag_table = self
            .dag_blas
            .table_handle()
            .map(|h| (self.dag_blas.table_bda(), h, DAG_CLOD_TIERS));
        let deform_table = deform_out.map(|o| (o.blas_table_bda, o.blas_table_handle));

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
        if let Some(out) = deform_out {
            self.reads.extend(out.read_handles);
        }
        let (build, _did_incremental) = PtlasTopLevel::prepare_indirect_from(
            d,
            &mut self.ptlas,
            prepared.config,
            prepared.cmds_bda,
            std::mem::size_of::<PtlasIndirectCommand>() as u64,
            prepared.count_bda,
            None,
            prepared.force_rebuild,
            deletions,
            cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
        )?;
        if let Some(frame) = rdg.resources_mut() {
            let site = engine_rhi::ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            self.slots[frame_slot].resources.declare(frame, site)?;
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
        if let Some(out) = deform_out {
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
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_mega_khr_tlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        update_pipes: super::RayUpdatePipelines,
        force_rebuild: bool,
        deform_out: Option<&super::deformed_mega::DeformedRecordOutput>,
        cam_in_origin: glam::Vec3,
        cur_tl: u64,
        deletions: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) -> Result<()> {
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let dag_table = self
            .dag_blas
            .table_handle()
            .map(|h| (self.dag_blas.table_bda(), h, DAG_CLOD_TIERS));
        let deform_table = deform_out.map(|o| (o.blas_table_bda, o.blas_table_handle));

        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            update_pipes,
            force_rebuild,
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
        if let Some(out) = deform_out {
            self.reads.extend(out.read_handles);
        }
        if let Some(frame) = rdg.resources_mut() {
            let site = engine_rhi::ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            self.slots[frame_slot].resources.declare(frame, site)?;
            self.clas_pool.declare(frame, site)?;
            self.dag_blas.declare(frame, site)?;
            self.khr_pool.declare(frame, site)?;
        }
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
        let slot = &mut self.slots[frame_slot];
        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
            retire_tl,
            deletions,
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        let mut tlas_deps = vec![(compact_id, RdgBufferUsage::AccelerationInput)];
        for h in self.dag_blas.slab_handles() {
            tlas_deps.push((rdg.track_buffer(h), RdgBufferUsage::AccelerationInput));
        }
        if let Some(out) = deform_out {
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
