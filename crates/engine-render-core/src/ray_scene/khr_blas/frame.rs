//! Standard vendor-agnostic Vulkan KHR triangle BLAS + persistent TLAS frame preparation.

use crate::ray_scene::{RayInput, RayScene};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::ResourceSiteDesc;
use engine_rhi_vulkan::{
    MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{BuildResources, RayTopLevel},
};
use std::collections::HashMap;
use std::sync::Arc;

impl RayScene {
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
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 4096 {
            self.touch_l1.resize(4096, (0, AssetId::INVALID));
        }
        self.static_emit_cache.ensure_sized();

        let frame_slot = input.frame_slot;
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let before_static = self.khr_pool.static_count();
        let mut blas_builds = Vec::new();
        self.emit_khr_instances(d, snapshot, assets, &mut input, &mut blas_builds)?;
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();
        let geom = input.geom_streaming;
        let asset_dag_id = input.asset_dag_id;
        let blocks = &snapshot.scene.static_frame;
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            let id = page.mesh;
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.khr_pool.static_blas_map.contains_key(&id) {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        page.material,
                        input.materials,
                    );
                    let _ = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (asset_dag_id.get(&id).copied(), geom),
                        !mat.cutout,
                        &mut blas_builds,
                    )?;
                }
            }
        }

        let empty_wind = HashMap::new();
        let (static_topology_changed, _) = self.persistent.sync_static_pages(
            blocks,
            &self.khr_pool.static_blas_map,
            &empty_wind,
            None,
            input.materials,
            input.surface_edits,
            prep_epoch,
            &mut self.static_emit_cache,
        )?;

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
            crate::ray_scene::persistent::FlushInput {
                frame_slot,
                pipelines: input.update_pipes,
                force_rebuild: static_topology_changed,
                asset_blas_table: None,
                deform_blas_table: None,
                cam_in_origin,
            },
        )?;
        self.bindings = prepared_gpu.bindings_bda;
        self.fixed_opaque = prepared_gpu.fixed_opaque;
        self.cutouts = if prepared_gpu.needs_coverage {
            prepared_gpu.bindings_bda
        } else {
            0
        };
        self.reads.push(prepared_gpu.bindings_handle);
        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
            self.khr_pool.declare(frame, site)?;
        }
        if self.khr_pool.static_count() > before_static {
            self.khr_pool
                .retire_static_scratches(retire_tl, input.deletions);
        }

        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
            retire_tl,
            input.deletions,
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        rdg.add_system(
            "RaySceneBuildKhrTLAS",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(compact_id, RdgBufferUsage::AccelerationInput)],
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(frame_slot);
        Ok(())
    }
}
