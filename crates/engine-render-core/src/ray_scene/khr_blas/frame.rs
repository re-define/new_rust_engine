//! Standard vendor-agnostic Vulkan KHR triangle BLAS + persistent TLAS frame preparation.

use crate::ray_scene::persistent::{FlushInput, StaticSyncInput};
use crate::ray_scene::static_emit::l1_slot;
use crate::ray_scene::{KhrTlasSubmit, RayInput, RayScene};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, StaticFrame};
use engine_core::AssetHandle;
use engine_rhi::ResourceSiteDesc;
use engine_rhi_vulkan::{
    MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{AccelerationBuild, BuildResources},
};
use std::sync::Arc;

impl RayScene {
    fn prepare_static_khr_pages(
        &mut self,
        d: &Arc<VulkanDevice>,
        blocks: &StaticFrame,
        assets: &AssetRegistry,
        input: &mut RayInput<'_>,
        prep_epoch: u64,
        blas_builds: &mut Vec<AccelerationBuild>,
    ) -> Result<()> {
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            let id = page.ray_mesh();
            let idx = l1_slot::<12>(id);
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.khr_pool.static_blas_map.contains_key(&id) {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        page.ray_material(),
                        input.materials,
                    );
                    let _ = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (input.asset_dag_id.get(&id).copied(), input.geom_streaming),
                        !mat.cutout,
                        blas_builds,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Standard Vulkan KHR triangle BLAS + TLAS path for GPUs without
    /// `VK_NV_cluster_acceleration_structure` (AMD RDNA2/3/4, Intel Arc, RTX 20/30).
    pub(crate) fn prepare_standard_khr(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        mut input: RayInput<'_>,
    ) -> Result<()> {
        let prep_epoch = self.begin_prepare_epoch();
        self.static_emit_cache.ensure_sized();

        let frame_slot = input.frame_slot;
        let before_static = self.khr_pool.static_count();
        let mut blas_builds = Vec::new();
        let wind = self.emit_khr_instances(d, snapshot, assets, &mut input, &mut blas_builds)?;
        self.slots[frame_slot].resources = BuildResources::default();

        let blocks = &snapshot.scene.static_frame;
        self.prepare_static_khr_pages(d, blocks, assets, &mut input, prep_epoch, &mut blas_builds)?;

        let (static_topology_changed, wind_hits) = self.persistent.sync_static_pages(
            StaticSyncInput {
                blocks,
                bottom: &self.khr_pool.static_blas_map,
                wind_map: &wind.poses,
                wind_base: wind.base,
                materials: input.materials,
                surface_edits: input.surface_edits,
                surface_pool_edits: input.surface_pool_edits,
                prep_epoch,
            },
            &mut self.static_emit_cache,
        )?;

        self.wind_stats[2] += wind_hits;
        for build in blas_builds {
            rdg.add_system(
                "RaySceneBuildKhrBLAS",
                RdgQueue::AsyncCompute,
                vec![],
                vec![],
                GpuCommand::acceleration(build),
                true,
            );
        }

        let retire_tl = input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
        self.dyn_stats = self.persistent.dyn_stats();
        let cam_in_origin = (snapshot.camera.world_pos - input.scene_origin).as_vec3();
        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            FlushInput {
                frame_slot,
                pipelines: input.update_pipes,
                force_rebuild: static_topology_changed,
                rebuilt_aids: &[],
                asset_blas_table: None,
                deform_blas_table: None,
                cam_in_origin,
            },
        )?;
        self.apply_surface_bindings(
            prepared_gpu.bindings_bda,
            prepared_gpu.bindings_handle,
            prepared_gpu.flags,
        );
        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
            self.khr_pool.declare(frame, site)?;
        }
        if self.khr_pool.static_count() > before_static {
            self.khr_pool
                .retire_static_scratches(retire_tl, input.deletions);
        }

        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        self.submit_khr_tlas(
            d,
            rdg,
            KhrTlasSubmit {
                pass_name: "RaySceneBuildKhrTLAS",
                frame_slot,
                compact_tlas_bda: prepared_gpu.compact_tlas_bda,
                total_count: prepared_gpu.total_count,
                can_refit: prepared_gpu.can_refit,
                deps: vec![(compact_id, RdgBufferUsage::AccelerationInput)],
                retire_tl,
                deletions: input.deletions,
            },
        )
    }
}
