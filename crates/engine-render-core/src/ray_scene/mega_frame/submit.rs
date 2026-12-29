//! MegaGeometry top-level acceleration structure submission (PTLAS and KHR TLAS fallback).

use crate::ray_scene::dag_blas::DAG_CLOD_TIERS;
use crate::ray_scene::persistent::FlushInput;
use crate::ray_scene::{RayScene, RayUpdatePipelines, deformed_mega::DeformedRecordOutput};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_rhi::{BufferHandle, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{PtlasIndirectCommand, PtlasTopLevel, RayTopLevel},
};
use std::sync::Arc;

pub(super) struct MegaSubmitInput<'a> {
    pub geom_streaming: &'a crate::geometry_streaming::GeometryStreamingSystem,
    pub frame_slot: usize,
    pub update_pipes: RayUpdatePipelines,
    pub force_rebuild: bool,
    pub deform_out: Option<&'a DeformedRecordOutput>,
    pub cam_in_origin: glam::Vec3,
    pub cur_tl: u64,
    pub deletions: &'a DeferredDeletionQueue,
}

impl RayScene {
    fn publish_mega_bindings_and_deps(
        &mut self,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        deform_out: Option<&DeformedRecordOutput>,
        bindings: (u64, BufferHandle, bool, bool),
        deps: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<()> {
        let (bindings_bda, bindings_handle, needs_coverage, fixed_opaque) = bindings;
        self.bindings = bindings_bda;
        self.fixed_opaque = fixed_opaque;
        self.cutouts = if needs_coverage { bindings_bda } else { 0 };
        self.reads.push(bindings_handle);
        self.reads.extend(geom_streaming.root_bank_handles());
        self.reads.extend(geom_streaming.stream_bank_handles_live());
        if let Some(out) = deform_out {
            self.reads.extend(out.read_handles);
        }
        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            self.slots[frame_slot].resources.declare(frame, site)?;
            self.clas_pool.declare(frame, site)?;
            self.dag_blas.declare(frame, site)?;
            self.khr_pool.declare(frame, site)?;
        }
        for h in self.dag_blas.slab_handles() {
            deps.push((rdg.track_buffer(h), RdgBufferUsage::AccelerationInput));
        }
        if let Some(out) = deform_out {
            deps.push((
                rdg.track_buffer(out.blas_storage_handle),
                RdgBufferUsage::AccelerationInput,
            ));
        }
        Ok(())
    }

    pub(super) fn emit_mega_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: MegaSubmitInput<'_>,
    ) -> Result<()> {
        let dag_table = self
            .dag_blas
            .table_handle()
            .map(|h| (self.dag_blas.table_bda(), h, DAG_CLOD_TIERS));
        let deform_table = input
            .deform_out
            .map(|o| (o.blas_table_bda, o.blas_table_handle));

        let prepared = self.persistent.flush_to_ptlas(
            d,
            rdg,
            FlushInput {
                frame_slot: input.frame_slot,
                pipelines: input.update_pipes,
                force_rebuild: input.force_rebuild,
                asset_blas_table: dag_table,
                deform_blas_table: deform_table,
                cam_in_origin: input.cam_in_origin,
            },
        )?;
        let (build, _did_incremental) = PtlasTopLevel::prepare_indirect_from(
            d,
            &mut self.ptlas,
            prepared.config,
            prepared.cmds_bda,
            std::mem::size_of::<PtlasIndirectCommand>() as u64,
            prepared.count_bda,
            None,
            prepared.force_rebuild,
            input.deletions,
            input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
        )?;
        let mut ptlas_deps = vec![
            (
                rdg.track_buffer(prepared.cmds_handle),
                RdgBufferUsage::AccelerationIndirectInput,
            ),
            (
                rdg.track_buffer(prepared.writes_handle),
                RdgBufferUsage::AccelerationInput,
            ),
        ];
        self.publish_mega_bindings_and_deps(
            rdg,
            input.geom_streaming,
            input.frame_slot,
            input.deform_out,
            (
                prepared.bindings_bda,
                prepared.bindings_handle,
                prepared.needs_coverage,
                prepared.fixed_opaque,
            ),
            &mut ptlas_deps,
        )?;
        if let (Some(frame), Some(ptlas)) = (rdg.resources_mut(), &self.ptlas) {
            let site = ResourceSiteDesc::new("RayScene", "ClusterAddresses", "Graphics");
            ptlas.declare(frame, site, true)?;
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

    pub(super) fn emit_mega_khr_tlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: MegaSubmitInput<'_>,
    ) -> Result<()> {
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let dag_table = self
            .dag_blas
            .table_handle()
            .map(|h| (self.dag_blas.table_bda(), h, DAG_CLOD_TIERS));
        let deform_table = input
            .deform_out
            .map(|o| (o.blas_table_bda, o.blas_table_handle));

        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            FlushInput {
                frame_slot: input.frame_slot,
                pipelines: input.update_pipes,
                force_rebuild: input.force_rebuild,
                asset_blas_table: dag_table,
                deform_blas_table: deform_table,
                cam_in_origin: input.cam_in_origin,
            },
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        let mut tlas_deps = vec![(compact_id, RdgBufferUsage::AccelerationInput)];
        self.publish_mega_bindings_and_deps(
            rdg,
            input.geom_streaming,
            input.frame_slot,
            input.deform_out,
            (
                prepared_gpu.bindings_bda,
                prepared_gpu.bindings_handle,
                prepared_gpu.needs_coverage,
                prepared_gpu.fixed_opaque,
            ),
            &mut tlas_deps,
        )?;
        let retire_tl = input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
        let slot = &mut self.slots[input.frame_slot];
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
        rdg.add_system(
            "MegaGeometryBuildTLAS",
            RdgQueue::AsyncCompute,
            vec![],
            tlas_deps,
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(input.frame_slot);
        Ok(())
    }
}
