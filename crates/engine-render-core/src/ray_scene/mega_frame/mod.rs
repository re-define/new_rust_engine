//! NV MegaGeometry frame orchestration: instance collection, BLAS/deform planning, and PTLAS/TLAS emission.

mod collect;
mod submit;

use super::dag_blas::DagBlasSyncInput;
use super::deformed_mega::{
    DeformPipelines, DeformRecordInput, DeformedFramePlan, DeformedMegaPool, DeformedRecordOutput,
    PoseRequest,
};
use super::persistent::StaticSyncInput;
use super::surfaces::{Blas, Surface};
use super::wind::{WindMap, WindRequests};
use super::{RayInput, RayPageTables, RayScene};
use crate::geometry_streaming::{ClasSyncInput, GeometryStreamingSystem};
use crate::{GpuCommand, GpuSystemGraph, RdgQueue, RenderSnapshot};
use anyhow::Result;
use collect::CollectMegaInput;
use engine_assets::{AssetRegistry, MeshAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::RayTracingBackend;
use engine_rhi_vulkan::{DeferredDeletionQueue, VulkanDevice, mega::BuildResources};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Weak},
};
use submit::MegaSubmitInput;

pub(super) struct CachedRaySharedPage {
    pub(super) weak: Weak<crate::snapshot::RenderColumns>,
    pub(super) origin: glam::DVec3,
    pub(super) surface_pool_edits: u32,
    pub(super) last_epoch: u64,
    pub(super) touched_meshes: Vec<AssetId>,
    pub(super) static_rows: Vec<(AssetId, [f32; 12], Surface)>,
}

pub(super) struct SkinnedDraw {
    pub(super) id: AssetId,
    pub(super) aid: u32,
    pub(super) skin_offset: u32,
    pub(super) prev_skin_offset: u32,
    pub(super) skin_count: u32,
    pub(super) tier: u8,
    pub(super) dist_sq: f32,
    pub(super) model: Mat4,
    pub(super) previous: Mat4,
    pub(super) surface: Surface,
}

#[derive(Default)]
pub(super) struct CollectedMegaFrame {
    pub(super) missing_khr: BTreeSet<AssetId>,
    pub(super) active_aids: Vec<u32>,
    pub(super) wind_requests: WindRequests,
    pub(super) wind_rows: Vec<(AssetId, u32, Mat4, Mat4, Surface)>,
    pub(super) skinned_draws: Vec<SkinnedDraw>,
    pub(super) cached_static_pages: Vec<usize>,
    pub(super) static_placements: Vec<(AssetId, Mat4, Surface)>,
    pub(super) placements: Vec<(AssetId, Mat4, Mat4, Surface)>,
    pub(super) wind_base: Option<u32>,
}

struct DeformPlanInput<'a> {
    geom_streaming: &'a GeometryStreamingSystem,
    asset_dag_id: &'a HashMap<AssetId, u32>,
    frame_slot: usize,
    page_tables: RayPageTables,
    skins_buf: (engine_rhi::BufferHandle, u64),
    deform_pipes: DeformPipelines,
    cur_tl: u64,
    deletions: &'a DeferredDeletionQueue,
}

struct PreparedDeformedPoses {
    deform_out: Option<DeformedRecordOutput>,
    pose_headers_base_bda: Option<u64>,
    skinned_pose_slots: Vec<Option<u32>>,
    wind_map: WindMap,
}

impl RayScene {
    fn build_missing_non_dag_khr_blas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        assets: &AssetRegistry,
        missing_khr: BTreeSet<AssetId>,
    ) -> Result<()> {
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
        Ok(())
    }

    fn plan_and_record_deformed_poses(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        wind_requests: WindRequests,
        skinned_draws: &mut [SkinnedDraw],
        input: DeformPlanInput<'_>,
    ) -> Result<PreparedDeformedPoses> {
        skinned_draws.sort_unstable_by(|a, b| a.dist_sq.total_cmp(&b.dist_sq));
        let mut deform_plan = DeformedFramePlan::default();
        // Reserve character poses first. A dense wind phase must fit as a
        // whole in the remaining capacity, including the vertex estimate.
        let mut skinned_pose_slots: Vec<Option<u32>> = Vec::with_capacity(skinned_draws.len());
        for draw in skinned_draws.iter() {
            let pslot = deform_plan.request_pose(
                input.geom_streaming,
                PoseRequest {
                    aid: draw.aid,
                    skin_offset: draw.skin_offset,
                    prev_skin_offset: draw.prev_skin_offset,
                    skin_count: draw.skin_count,
                    strength: 1.0,
                    clod_tier: draw.tier,
                    is_wind: false,
                },
            );
            skinned_pose_slots.push(pslot);
        }
        let chosen_wind = wind_requests.select(
            &mut self.selected_wind,
            deform_plan.wind_capacity(),
            |id, _| {
                let aid = *input.asset_dag_id.get(&id)?;
                let info = input.geom_streaming.asset_ray_info(aid)?;
                (info.has_skin_stream && info.root_uploaded && info.fine_skin_clusters > 0)
                    .then_some((aid, info.fine_skin_clusters as usize))
            },
        );
        let mut wind_pose_keys = Vec::with_capacity(chosen_wind.len());
        for pose in chosen_wind {
            if let Some(pslot) = deform_plan.request_pose(
                input.geom_streaming,
                PoseRequest {
                    aid: pose.asset,
                    skin_offset: pose.offset,
                    prev_skin_offset: pose.previous,
                    skin_count: pose.count,
                    strength: pose.range.strength(),
                    clod_tier: 0,
                    is_wind: true,
                },
            ) {
                wind_pose_keys.push((pose.id, pose.offset, pslot));
            }
        }
        self.wind_stats[0] = deform_plan.wind_poses;
        self.wind_stats[1] = deform_plan.wind_est_tris;

        let pose_headers_base_bda = self.deformed.prepare_slot_headers(
            d,
            input.frame_slot,
            &deform_plan,
            input.cur_tl,
            input.deletions,
        )?;
        let deform_out = self.deformed.record(
            d,
            rdg,
            DeformRecordInput {
                geom: input.geom_streaming,
                clas_pool: &self.clas_pool,
                plan: &deform_plan,
                frame_slot: input.frame_slot,
                page_tables: input.page_tables,
                skins_buf: input.skins_buf,
                pipes: input.deform_pipes,
            },
        )?;
        let mut wind_map: WindMap = HashMap::with_capacity(wind_pose_keys.len());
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
        Ok(PreparedDeformedPoses {
            deform_out,
            pose_headers_base_bda,
            skinned_pose_slots,
            wind_map,
        })
    }

    fn emit_mega_dynamic_instances(
        &mut self,
        mut collected: CollectedMegaFrame,
        deformed: &PreparedDeformedPoses,
        cam_in_origin: glam::Vec3,
        prep_epoch: u64,
    ) {
        for (id, offset, model, previous, surface) in collected.wind_rows {
            let pose = deformed.wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for (draw, &pose_slot) in collected
            .skinned_draws
            .into_iter()
            .zip(&deformed.skinned_pose_slots)
        {
            let blas = if let (Some(pslot), Some(base_bda)) =
                (pose_slot, deformed.pose_headers_base_bda)
            {
                Some(Blas {
                    address: DeformedMegaPool::encode_indirect_blas(pslot),
                    data: DeformedMegaPool::pose_header_bda(base_bda, pslot),
                })
            } else {
                self.static_emit_cache
                    .lookup_blas(prep_epoch, draw.id, &self.bottom)
            };
            if let Some(blas) = blas {
                self.persistent.emit_dynamic_animated(
                    draw.model,
                    draw.previous,
                    blas,
                    draw.surface,
                );
            }
        }
        let cached_static_count: usize = collected
            .cached_static_pages
            .iter()
            .filter_map(|k| self.shared_page_cache.get(k))
            .map(|p| p.static_rows.len())
            .sum();
        let dyn_total_est = self.persistent.dyn_stats()[0] as usize
            + collected.placements.len()
            + collected.static_placements.len()
            + cached_static_count;
        if dyn_total_est > super::persistent::RAY_DYN_RESERVED {
            let dist2 = |m: &Mat4| (m.w_axis.truncate() - cam_in_origin).length_squared();
            collected
                .placements
                .sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
            collected
                .static_placements
                .sort_unstable_by(|a, b| dist2(&a.1).total_cmp(&dist2(&b.1)));
        }
        for (id, model, previous, surface) in collected.placements {
            if let Some(blas) = self
                .static_emit_cache
                .lookup_blas(prep_epoch, id, &self.bottom)
            {
                self.persistent
                    .emit_dynamic_animated(model, previous, blas, surface);
            }
        }
        for page_key in collected.cached_static_pages {
            if let Some(cached) = self.shared_page_cache.get(&page_key) {
                for &(id, transform, surface) in &cached.static_rows {
                    if let Some(blas) =
                        self.static_emit_cache
                            .lookup_blas(prep_epoch, id, &self.bottom)
                    {
                        self.persistent
                            .emit_dynamic_pretransposed(transform, blas, surface);
                    }
                }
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
    }

    pub(super) fn prepare_mega_geometry(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        let RayInput {
            frame_slot,
            scene_origin,
            surface_edits,
            surface_pool_edits,
            skins_buf,
            update_pipes,
            clas_pipes,
            blas_pipes,
            deform_pipes,
            geom_streaming,
            asset_dag_id,
            camera_packet,
            cur_tl,
            deletions,
            materials,
            wind,
        } = input;
        let prep_epoch = self.begin_prepare_epoch();
        self.slots[frame_slot].resources = BuildResources::default();

        // 1. Synchronize Per-Page NV CLAS & Template compacted pool with `.ndag` pages.
        self.clas_pool.sync_pages(
            d,
            rdg,
            ClasSyncInput {
                geom: geom_streaming,
                pipes: clas_pipes,
                slot_resources: &mut self.slots[frame_slot].resources,
                frame_slot,
                cur_tl,
                deferred: deletions,
            },
        )?;

        let cam_in_origin = (snapshot.camera.world_pos - scene_origin).as_vec3();
        let mut collected = self.collect_mega_instances(CollectMegaInput {
            snapshot,
            assets,
            origin: scene_origin,
            surface_pool_edits,
            cam_in_origin,
            prep_epoch,
            use_wind: wind == crate::RayWind::Near,
            asset_dag_id,
            materials,
        });

        // 2. Build compacted 3-tier `.ndag` Cluster-BLASes on GPU for any dirty static assets.
        let page_tables = RayPageTables::bind(rdg, camera_packet);
        self.dag_blas.sync_assets(
            d,
            rdg,
            DagBlasSyncInput {
                geom: geom_streaming,
                clas_pool: &self.clas_pool,
                active_aids: &collected.active_aids,
                page_tables,
                pipes: blas_pipes,
                frame_slot,
                cur_tl,
                deferred: deletions,
            },
            &mut self.rebuilt_aids,
        )?;

        // 3. Build standard KHR BLASes ONLY for rare non-DAG static meshes (e.g. `WATER` quads).
        let missing_khr = std::mem::take(&mut collected.missing_khr);
        self.build_missing_non_dag_khr_blas(d, rdg, assets, missing_khr)?;

        // 4. Plan & record unified GPU deformed poses (wind + skinned actors).
        let wind_requests = std::mem::take(&mut collected.wind_requests);
        let deformed = self.plan_and_record_deformed_poses(
            d,
            rdg,
            wind_requests,
            &mut collected.skinned_draws,
            DeformPlanInput {
                geom_streaming,
                asset_dag_id,
                frame_slot,
                page_tables,
                skins_buf,
                deform_pipes,
                cur_tl,
                deletions,
            },
        )?;

        // 5. Emit dynamic instances nearest-to-camera first & sync persistent static pages.
        let wind_base = collected.wind_base;
        self.persistent.begin_frame(scene_origin);
        self.emit_mega_dynamic_instances(collected, &deformed, cam_in_origin, prep_epoch);

        let (static_topology_changed, static_wind_hits) = self.persistent.sync_static_pages(
            StaticSyncInput {
                blocks: &snapshot.scene.static_frame,
                bottom: &self.bottom,
                wind_map: &deformed.wind_map,
                wind_base,
                materials,
                surface_edits,
                surface_pool_edits,
                prep_epoch,
            },
            &mut self.static_emit_cache,
        )?;
        self.wind_stats[2] += static_wind_hits;
        self.dyn_stats = self.persistent.dyn_stats();

        let use_ptlas = geom_streaming.ray_backend != crate::RayAccelBackend::KhrTlas
            && d.supports_partitioned_acceleration();
        let submit = MegaSubmitInput {
            geom_streaming,
            frame_slot,
            update_pipes,
            // Incremental PTLAS dirties only static slots referencing `self.rebuilt_aids`.
            force_rebuild: !use_ptlas
                && (static_topology_changed
                    || !self.rebuilt_aids.is_empty()
                    || deformed.deform_out.is_some()),
            deform_out: deformed.deform_out.as_ref(),
            cam_in_origin,
            cur_tl,
            deletions,
        };
        if use_ptlas {
            self.emit_mega_ptlas(d, rdg, submit)
        } else {
            self.emit_mega_khr_tlas(d, rdg, submit)
        }
    }
}
