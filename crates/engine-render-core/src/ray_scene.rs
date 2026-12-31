//! Unified MegaGeometry RayScene (`ray_scene`).
//!
//! All static meshes (including small props, voxel trees, and HLOD proxies) share `.ndag`
//! Per-Page CLAS + GPU-driven 3-tier CLOD Cluster-BLAS (`DagBlasPool`), while all skinned
//! characters (including `UAFMass` aliased crowds) and near-field wind foliage share ONE unified
//! `.ndag` GPU deformation pipeline (`DeformedMegaPool`) with 1 TLAS instance per actor.

mod assembly;
mod dag_blas;
mod deformed_mega;
mod khr_blas;
mod mega_frame;
mod persistent;
mod static_emit;
mod surfaces;
#[cfg(test)]
mod tests;

pub(crate) use dag_blas::BlasPipelines;
pub(crate) use deformed_mega::DeformPipelines;
pub(crate) use persistent::RayUpdatePipelines;

use crate::geometry_streaming::{ClasPagePool, ClasPipelines, GeometryStreamingSystem};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue, RenderSnapshot};
use anyhow::Result;
use dag_blas::DagBlasPool;
use deformed_mega::DeformedMegaPool;
use engine_assets::{AssetRegistry, MaterialKey};
use engine_core::AssetId;
use engine_rhi::BufferHandle;
use engine_rhi_vulkan::{DeferredDeletionQueue, MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use surfaces::Blas;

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
    fixed_opaque: bool,
    opaque_geometry: bool,
    interpreted_materials: bool,
    interpreted_cutouts: bool,
    reads: Vec<BufferHandle>,
    selected_wind: HashSet<(AssetId, u32)>,
    pub(crate) wind_stats: [u32; 3],
    /// `[emitted_dyn, capacity, dropped_dyn]` for `PersistentRayPool`.
    pub(crate) dyn_stats: [u32; 3],
    prepare_epoch: u64,
    touch_l1: Vec<(u64, AssetId)>,
    static_emit_cache: static_emit::StaticEmitCache,
    shared_page_cache: HashMap<usize, mega_frame::CachedRaySharedPage>,
    rebuilt_aids: Vec<u32>,
    persistent: persistent::PersistentRayPool,
    ptlas: Option<PtlasTopLevel>,
    last_tlas_slot: Option<usize>,
}

#[inline]
pub(super) fn is_valid_affine(m: Mat4) -> bool {
    if !m.is_finite() {
        return false;
    }
    let det3 = m
        .x_axis
        .truncate()
        .cross(m.y_axis.truncate())
        .dot(m.z_axis.truncate());
    det3.abs() >= 1e-12
}

pub(super) fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RayMaterial {
    pub slot: u32,
    pub cutout: bool,
    pub interpreted: bool,
    pub cutout_interpreted: bool,
}

/// Both address tables occupy the tail of one frame-slot CameraPacket. The
/// selector also reads the page banks themselves, tracked by their own handles.
#[derive(Clone, Copy)]
pub(crate) struct RayPageTables {
    packet: crate::RdgBufferId,
    addresses: (u64, u64),
}

impl RayPageTables {
    fn bind(rdg: &mut GpuSystemGraph, packet: crate::BufferRef) -> Self {
        Self {
            packet: rdg.track_buffer(packet.handle),
            addresses: crate::snapshot::CameraPacket::geometry_table_addresses(
                packet.device_address,
            ),
        }
    }

    fn read(self, buffers: &mut Vec<(crate::RdgBufferId, RdgBufferUsage)>) -> (u64, u64) {
        buffers.push((self.packet, RdgBufferUsage::ComputeStorageRead));
        self.addresses
    }
}

pub(crate) struct RayInput<'a> {
    /// The submission slot retired by the render thread. Snapshot IDs may repeat or skip.
    pub frame_slot: usize,
    pub wind: crate::RayWind,
    pub scene_origin: glam::DVec3,
    pub surface_edits: u32,
    pub surface_pool_edits: u32,
    pub skins_buf: (BufferHandle, u64),
    pub update_pipes: RayUpdatePipelines,
    pub clas_pipes: ClasPipelines,
    pub blas_pipes: BlasPipelines,
    pub deform_pipes: DeformPipelines,
    pub geom_streaming: &'a mut GeometryStreamingSystem,
    pub asset_dag_id: &'a HashMap<AssetId, u32>,
    pub camera_packet: crate::BufferRef,
    pub cur_tl: u64,
    pub deletions: &'a DeferredDeletionQueue,
    pub materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
}

pub(super) struct KhrTlasSubmit<'a> {
    pub pass_name: &'static str,
    pub frame_slot: usize,
    pub compact_tlas_bda: u64,
    pub total_count: u32,
    pub can_refit: bool,
    pub deps: Vec<(RdgBufferId, RdgBufferUsage)>,
    pub retire_tl: u64,
    pub deletions: &'a DeferredDeletionQueue,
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
    /// True when zero alpha-cutout surfaces exist in the TLAS (trace-only / shadow rays can safely use `RAY_FLAG_FORCE_OPAQUE`).
    pub fn opaque_geometry(&self) -> bool {
        self.opaque_geometry
    }
    /// Select a pure RayQuery traversal / shadow pipeline from scene cutout capabilities.
    #[inline]
    pub fn select_traversal_pipeline(
        &self,
        fixed_opaque: engine_rhi::PipelineHandle,
        no_cutout_vm: engine_rhi::PipelineHandle,
        full: engine_rhi::PipelineHandle,
    ) -> engine_rhi::PipelineHandle {
        if self.opaque_geometry {
            fixed_opaque
        } else if !self.interpreted_cutouts {
            no_cutout_vm
        } else {
            full
        }
    }
    /// Select a ray-hit shading pipeline from scene material capabilities.
    #[inline]
    pub fn select_shade_pipeline(
        &self,
        fixed_opaque: engine_rhi::PipelineHandle,
        no_vm: engine_rhi::PipelineHandle,
        full: engine_rhi::PipelineHandle,
    ) -> engine_rhi::PipelineHandle {
        if self.interpreted_materials {
            full
        } else if self.fixed_opaque {
            fixed_opaque
        } else {
            no_vm
        }
    }
    pub fn has_interpreted_materials(&self) -> bool {
        self.interpreted_materials
    }
    pub fn has_interpreted_cutout(&self) -> bool {
        self.interpreted_cutouts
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
        self.opaque_geometry = false;
        self.interpreted_materials = false;
        self.interpreted_cutouts = false;
        self.tlas = 0;
    }
    /// Surface reconstruction and cutout coverage fetch attributes behind
    /// these addresses. Opaque-only visibility queries do not need them.
    pub fn surface_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(crate::RdgBufferId, RdgBufferUsage)>,
    ) {
        for &b in &self.reads {
            buffers.push((rdg.track_buffer(b), RdgBufferUsage::ComputeStorageRead));
        }
    }

    /// The same AssetId can outlive a raster variant. Drop its borrowed BLAS
    /// binding before the DAG slot is reused, including cached static-page rows.
    pub(crate) fn invalidate_mesh_binding(&mut self, id: AssetId) {
        if self.bottom.remove(&id).is_some() {
            self.invalidate_static_instances();
        }
    }

    fn invalidate_static_instances(&mut self) {
        self.persistent.invalidate_all();
        self.last_tlas_slot = None;
    }

    pub(super) fn begin_prepare_epoch(&mut self) -> u64 {
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        if self.touch_l1.len() != static_emit::TOUCH_L1_LEN {
            self.touch_l1
                .resize(static_emit::TOUCH_L1_LEN, (0, AssetId::INVALID));
        }
        self.prepare_epoch
    }

    fn apply_surface_bindings(
        &mut self,
        bindings_bda: u64,
        bindings_handle: BufferHandle,
        flags: persistent::RaySurfaceFlags,
    ) {
        self.bindings = bindings_bda;
        self.fixed_opaque = flags.fixed_opaque;
        self.opaque_geometry = flags.opaque_geometry;
        self.interpreted_materials = flags.has_interpreted;
        self.interpreted_cutouts = flags.has_cutout_interpreted;
        self.cutouts = if flags.needs_coverage {
            bindings_bda
        } else {
            0
        };
        self.reads.push(bindings_handle);
    }

    pub(super) fn submit_khr_tlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        submit: KhrTlasSubmit<'_>,
    ) -> Result<()> {
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let refit = submit.can_refit.then_some(refit_source).flatten();
        let slot = &mut self.slots[submit.frame_slot];
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            submit.compact_tlas_bda,
            submit.total_count,
            refit,
            submit.retire_tl,
            submit.deletions,
        )?;
        rdg.add_system(
            submit.pass_name,
            RdgQueue::AsyncCompute,
            vec![],
            submit.deps,
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(submit.frame_slot);
        Ok(())
    }

    pub(crate) fn unregister_dag_asset(
        &mut self,
        aid: u32,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        self.dag_blas.unregister_asset(aid, retire, deferred);
    }

    pub(crate) fn retire_meshes(
        &mut self,
        all: bool,
        ids: &HashSet<AssetId>,
        idle_frames: u64,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let before = self.touched.len();
        self.touched.retain(|id, when| {
            !all && !ids.contains(id) && self.epoch.saturating_sub(*when) <= idle_frames
        });
        if before == self.touched.len() && !all && ids.is_empty() {
            return;
        }
        self.invalidate_static_instances();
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
        if !input.geom_streaming.clas_tracking_enabled
            && d.supports_ray_queries()
            && d.supports_acceleration_structures()
        {
            return self.prepare_standard_khr(d, rdg, snapshot, assets, input);
        }
        self.prepare_mega_geometry(d, rdg, snapshot, assets, input)
    }
}
