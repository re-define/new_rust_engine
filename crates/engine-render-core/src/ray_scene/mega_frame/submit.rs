//! MegaGeometry top-level acceleration structure submission (PTLAS and KHR TLAS fallback).

use crate::ray_scene::dag_blas::DAG_CLOD_TIERS;
use crate::ray_scene::{RayScene, RayUpdatePipelines, deformed_mega::DeformedRecordOutput};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_rhi_vulkan::{
    DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{PtlasIndirectCommand, PtlasTopLevel, RayTopLevel},
};
use std::sync::Arc;

impl RayScene {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_mega_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        update_pipes: RayUpdatePipelines,
        dag_blas_rebuilt: bool,
        deform_out: Option<&DeformedRecordOutput>,
        cam_in_origin: glam::Vec3,
        cur_tl: u64,
        deletions: &DeferredDeletionQueue,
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
    pub(super) fn emit_mega_khr_tlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        update_pipes: RayUpdatePipelines,
        force_rebuild: bool,
        deform_out: Option<&DeformedRecordOutput>,
        cam_in_origin: glam::Vec3,
        cur_tl: u64,
        deletions: &DeferredDeletionQueue,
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
