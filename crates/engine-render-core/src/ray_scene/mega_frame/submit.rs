//! MegaGeometry top-level acceleration structure submission (PTLAS and KHR TLAS fallback).

use crate::ray_scene::dag_blas::{DAG_CLOD_TIERS, DagBlasPool};
use crate::ray_scene::persistent::{FlushInput, RaySurfaceFlags};
use crate::ray_scene::{
    KhrTlasSubmit, RayScene, RayUpdatePipelines, deformed_mega::DeformedRecordOutput,
};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_rhi::{BufferHandle, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{PTLAS_INDIRECT_COMMAND_BYTES, PtlasTopLevel},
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

struct PublishedMegaBindings {
    bindings_bda: u64,
    bindings_handle: BufferHandle,
    flags: RaySurfaceFlags,
}

fn make_flush_input<'a>(
    dag_blas: &DagBlasPool,
    rebuilt_aids: &'a [u32],
    input: &MegaSubmitInput<'_>,
) -> FlushInput<'a> {
    let dag_table = dag_blas
        .table_handle()
        .map(|h| (dag_blas.table_bda(), h, DAG_CLOD_TIERS));
    let deform_table = input
        .deform_out
        .map(|o| (o.blas_table_bda, o.blas_table_handle));
    FlushInput {
        frame_slot: input.frame_slot,
        pipelines: input.update_pipes,
        force_rebuild: input.force_rebuild,
        rebuilt_aids,
        asset_blas_table: dag_table,
        deform_blas_table: deform_table,
        cam_in_origin: input.cam_in_origin,
    }
}

impl RayScene {
    fn publish_mega_bindings_and_deps(
        &mut self,
        rdg: &mut GpuSystemGraph,
        geom_streaming: &crate::geometry_streaming::GeometryStreamingSystem,
        frame_slot: usize,
        deform_out: Option<&DeformedRecordOutput>,
        b: PublishedMegaBindings,
        deps: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> Result<()> {
        self.apply_surface_bindings(b.bindings_bda, b.bindings_handle, b.flags);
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
        let flush = make_flush_input(&self.dag_blas, &self.rebuilt_aids, &input);
        let prepared = self.persistent.flush_to_ptlas(d, rdg, flush)?;
        let (build, _did_incremental) = PtlasTopLevel::prepare_indirect_from(
            d,
            &mut self.ptlas,
            engine_rhi_vulkan::mega::PtlasBuildInput {
                cfg: prepared.config,
                src_infos_bda: prepared.cmds_bda,
                src_infos_bytes: (2 * PTLAS_INDIRECT_COMMAND_BYTES) as u64,
                src_infos_count_bda: prepared.count_bda,
                prev_src: None,
                force_rebuild: prepared.force_rebuild,
                deletions: input.deletions,
                retire_tl: input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
            },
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
        if let Some(updates_handle) = prepared.updates_handle {
            ptlas_deps.push((
                rdg.track_buffer(updates_handle),
                RdgBufferUsage::AccelerationInput,
            ));
        }
        self.publish_mega_bindings_and_deps(
            rdg,
            input.geom_streaming,
            input.frame_slot,
            input.deform_out,
            PublishedMegaBindings {
                bindings_bda: prepared.bindings_bda,
                bindings_handle: prepared.bindings_handle,
                flags: prepared.flags,
            },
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
        let flush = make_flush_input(&self.dag_blas, &self.rebuilt_aids, &input);
        let prepared_gpu = self.persistent.flush_to_gpu(d, rdg, flush)?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        let mut tlas_deps = vec![(compact_id, RdgBufferUsage::AccelerationInput)];
        self.publish_mega_bindings_and_deps(
            rdg,
            input.geom_streaming,
            input.frame_slot,
            input.deform_out,
            PublishedMegaBindings {
                bindings_bda: prepared_gpu.bindings_bda,
                bindings_handle: prepared_gpu.bindings_handle,
                flags: prepared_gpu.flags,
            },
            &mut tlas_deps,
        )?;
        self.submit_khr_tlas(
            d,
            rdg,
            KhrTlasSubmit {
                pass_name: "MegaGeometryBuildTLAS",
                frame_slot: input.frame_slot,
                compact_tlas_bda: prepared_gpu.compact_tlas_bda,
                total_count: prepared_gpu.total_count,
                can_refit: prepared_gpu.can_refit,
                deps: tlas_deps,
                retire_tl: input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
                deletions: input.deletions,
            },
        )
    }
}
