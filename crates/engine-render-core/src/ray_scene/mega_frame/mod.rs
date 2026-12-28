//! NV MegaGeometry frame orchestration: instance collection, BLAS/deform planning, and PTLAS/TLAS emission.

mod collect;
mod submit;

use super::deformed_mega::{DeformedFramePlan, DeformedMegaPool, WindRequests};
use super::surfaces::{Blas, Surface};
use super::{RayInput, RayScene};
use crate::{GpuCommand, GpuSystemGraph, RdgQueue, RenderSnapshot};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::RayTracingBackend;
use engine_rhi_vulkan::{MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::BuildResources};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

#[allow(clippy::type_complexity)]
pub(super) struct CollectedMegaFrame {
    pub(super) missing_khr: BTreeSet<AssetId>,
    pub(super) active_aids: Vec<u32>,
    pub(super) wind_requests: WindRequests,
    pub(super) wind_rows: Vec<(AssetId, u32, Mat4, Mat4, Surface)>,
    pub(super) skinned_draws: Vec<(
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
    pub(super) static_placements: Vec<(AssetId, Mat4, Surface)>,
    pub(super) placements: Vec<(AssetId, Mat4, Mat4, Surface)>,
    pub(super) wind_base: Option<u32>,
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
}
