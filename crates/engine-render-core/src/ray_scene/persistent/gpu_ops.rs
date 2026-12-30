//! Shared GPU compute uploads (`RaySceneClearPass`, `RayScenePatchPass`, `RaySceneMotionUpload`)
//! and standard KHR TLAS compaction (`RaySceneCompactPass`).

use super::buffers::{RayGpuBuffers, audit_pool_buffers, ensure_upload_buffer};
use super::{
    MAX_RAY_INSTANCES, MOTION_TAIL_CAPACITY, MOTION_TAIL_OFFSET, PersistentRayPool,
    PreparedGpuTlas, RAY_DYN_RESERVED, RayPatch, RayUpdatePipelines,
};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryLocation, VulkanDevice};
use std::sync::Arc;

/// Inputs shared by [`PersistentRayPool::flush_to_ptlas`] and [`PersistentRayPool::flush_to_gpu`].
pub(in crate::ray_scene) struct FlushInput<'a> {
    pub(in crate::ray_scene) frame_slot: usize,
    pub(in crate::ray_scene) pipelines: RayUpdatePipelines,
    pub(in crate::ray_scene) force_rebuild: bool,
    pub(in crate::ray_scene) rebuilt_aids: &'a [u32],
    pub(in crate::ray_scene) asset_blas_table: Option<(u64, BufferHandle, u32)>,
    pub(in crate::ray_scene) deform_blas_table: Option<(u64, BufferHandle)>,
    pub(in crate::ray_scene) cam_in_origin: glam::Vec3,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PatchPush {
    patches_bda: u64,
    tlas_bda: u64,
    bindings_bda: u64,
    count: u32,
    max_slots: u32,
}
crate::assert_push_abi!(PatchPush => crate::shaders::RAY_SCENE_PATCH_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ClearPush {
    slots_bda: u64,
    tlas_bda: u64,
    count: u32,
    max_slots: u32,
}
crate::assert_push_abi!(ClearPush => crate::shaders::RAY_SCENE_CLEAR_COMP_PUSH_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CompactPush {
    src_tlas_bda: u64,
    dst_tlas_bda: u64,
    bindings_bda: u64,
    asset_blas_table_bda: u64,
    deform_blas_table_bda: u64,
    dyn_count: u32,
    static_base: u32,
    static_count: u32,
    max_slots: u32,
    motion_len: u32,
    clod_tier_count: u32,
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    _pad0: u32,
}
crate::assert_push_abi!(CompactPush => crate::shaders::RAY_SCENE_COMPACT_COMP_PUSH_BYTES);

#[derive(Clone, Copy)]
struct PatchTargets {
    tlas_bda: u64,
    tlas_id: RdgBufferId,
    bindings_bda: u64,
    bindings_id: RdgBufferId,
}

pub(super) fn append_blas_table_deps(
    rdg: &mut GpuSystemGraph,
    deps: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    asset_blas_table: Option<(u64, BufferHandle, u32)>,
    deform_blas_table: Option<(u64, BufferHandle)>,
) {
    if let Some((_, handle, _)) = asset_blas_table {
        deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
    }
    if let Some((_, handle)) = deform_blas_table {
        deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
    }
}

fn record_clear_pass(
    d: &Arc<VulkanDevice>,
    rdg: &mut GpuSystemGraph,
    clear_slots: &[u32],
    targets: PatchTargets,
    upload_slot: &mut Option<GpuBuffer>,
    pipeline: PipelineHandle,
) -> Result<()> {
    if clear_slots.is_empty() {
        return Ok(());
    }
    let bytes = bytemuck::cast_slice::<_, u8>(clear_slots);
    let buf = ensure_upload_buffer(
        upload_slot,
        d,
        "RayClearUpload",
        bytes.len() as u64,
        1024,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    buf.write_mapped(0, bytes)?;
    let clear_id = rdg.track_buffer(buf.handle);
    let pc = ClearPush {
        slots_bda: buf.device_address,
        tlas_bda: targets.tlas_bda,
        count: clear_slots.len() as u32,
        max_slots: MAX_RAY_INSTANCES as u32,
    };
    rdg.add_system(
        "RaySceneClearPass",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (clear_id, RdgBufferUsage::ComputeStorageRead),
            (targets.tlas_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(pipeline, &pc, [pc.count.div_ceil(64), 1, 1]),
        false,
    );
    Ok(())
}

fn record_patch_pass(
    d: &Arc<VulkanDevice>,
    rdg: &mut GpuSystemGraph,
    patches: &[RayPatch],
    targets: PatchTargets,
    upload_slot: &mut Option<GpuBuffer>,
    pipeline: PipelineHandle,
) -> Result<()> {
    if patches.is_empty() {
        return Ok(());
    }
    let bytes = bytemuck::cast_slice::<_, u8>(patches);
    let buf = ensure_upload_buffer(
        upload_slot,
        d,
        "RayPatchUpload",
        bytes.len() as u64,
        4096,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    buf.write_mapped(0, bytes)?;
    let patch_id = rdg.track_buffer(buf.handle);
    let pc = PatchPush {
        patches_bda: buf.device_address,
        tlas_bda: targets.tlas_bda,
        bindings_bda: targets.bindings_bda,
        count: patches.len() as u32,
        max_slots: MAX_RAY_INSTANCES as u32,
    };
    rdg.add_system(
        "RayScenePatchPass",
        RdgQueue::AsyncCompute,
        vec![],
        vec![
            (patch_id, RdgBufferUsage::ComputeStorageRead),
            (targets.tlas_id, RdgBufferUsage::ComputeStorageWrite),
            (targets.bindings_id, RdgBufferUsage::ComputeStorageWrite),
        ],
        GpuCommand::compute(pipeline, &pc, [pc.count.div_ceil(64), 1, 1]),
        false,
    );
    Ok(())
}

fn record_motion_upload(
    d: &Arc<VulkanDevice>,
    rdg: &mut GpuSystemGraph,
    motion: &mut Vec<u32>,
    deltas: &[[f32; 12]],
    bindings_id: RdgBufferId,
    upload_slot: &mut Option<GpuBuffer>,
) -> Result<u32> {
    motion.resize(motion.len().next_multiple_of(4), 0);
    let motion_len = motion.len() as u32;
    if motion.is_empty() {
        return Ok(motion_len);
    }
    let idx_bytes = bytemuck::cast_slice::<_, u8>(motion);
    let delta_bytes = bytemuck::cast_slice::<_, u8>(deltas);
    let total_motion = (idx_bytes.len() + delta_bytes.len()) as u64;
    ensure!(
        total_motion <= MOTION_TAIL_CAPACITY,
        "RayScene dynamic motion tail {} exceeds capacity {}",
        total_motion,
        MOTION_TAIL_CAPACITY
    );
    let buf = ensure_upload_buffer(
        upload_slot,
        d,
        "RayMotionUpload",
        total_motion,
        4096,
        BufferUsage::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    buf.write_mapped(0, idx_bytes)?;
    if !delta_bytes.is_empty() {
        buf.write_mapped(idx_bytes.len(), delta_bytes)?;
    }
    let src_id = rdg.track_buffer(buf.handle);
    rdg.copy_buffer_range(
        "RaySceneMotionUpload",
        RdgQueue::AsyncCompute,
        engine_rdg::BufferCopyRange {
            src: src_id,
            src_offset: 0,
            dst: bindings_id,
            dst_offset: MOTION_TAIL_OFFSET,
            size: total_motion,
        },
    );
    Ok(motion_len)
}

impl PersistentRayPool {
    pub(super) fn resolve_clod_anchor(
        &mut self,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        cam_in_origin: glam::Vec3,
    ) -> (glam::Vec3, glam::Vec3, bool) {
        if asset_blas_table.is_some_and(|(_, _, t)| t >= 3) {
            const CELL_M: f32 = 16.0;
            let cell_center = |c: [i32; 3]| {
                glam::Vec3::new(
                    (c[0] as f32 + 0.5) * CELL_M,
                    (c[1] as f32 + 0.5) * CELL_M,
                    (c[2] as f32 + 0.5) * CELL_M,
                )
            };
            let cell = [
                (cam_in_origin.x / CELL_M).floor() as i32,
                (cam_in_origin.y / CELL_M).floor() as i32,
                (cam_in_origin.z / CELL_M).floor() as i32,
            ];
            let prev_cell = self.last_clod_anchor;
            let cur_pos = cell_center(cell);
            let prev_pos = prev_cell.map_or(cur_pos, cell_center);
            let shifted = prev_cell.is_some() && prev_cell != Some(cell);
            self.last_clod_anchor = Some(cell);
            (prev_pos, cur_pos, shifted)
        } else {
            (cam_in_origin, cam_in_origin, false)
        }
    }

    /// Shared steps 1-3: upload and dispatch `RaySceneClearPass`, `RayScenePatchPass`,
    /// and `RaySceneMotionUpload`. Returns `(tlas_id, bindings_id, motion_len)`.
    pub(super) fn flush_patches_and_motion(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
    ) -> Result<(RdgBufferId, RdgBufferId, u32)> {
        if self.gpu.is_none() {
            self.gpu = Some(RayGpuBuffers::new(d)?);
        }
        // Clear any trailing dynamic slots from last frame that are no longer active.
        if self.dyn_count < self.prev_dyn_count {
            for slot in self.dyn_count..self.prev_dyn_count {
                self.push_clear(slot as u32);
            }
        }
        self.finalize_slot_ops();

        let gpu = self.gpu.as_mut().unwrap();
        let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let targets = PatchTargets {
            tlas_bda: gpu.tlas.device_address,
            tlas_id: rdg.track_buffer(gpu.tlas.handle),
            bindings_bda: gpu.bindings.device_address,
            bindings_id: rdg.track_buffer(gpu.bindings.handle),
        };

        // 1. Clear retired static/dynamic slots (`blas = 0`) in GpuOnly VRAM first.
        record_clear_pass(
            d,
            rdg,
            &self.clear_slots,
            targets,
            &mut upload.clears,
            pipelines.clear,
        )?;
        // 2. Scatter deduplicated dirty `RayPatch`es into GpuOnly VRAM.
        record_patch_pass(
            d,
            rdg,
            &self.patches,
            targets,
            &mut upload.patches,
            pipelines.patch,
        )?;
        // 3. Copy compact dynamic motion index/delta tail into `bindings_buf` at fixed `MOTION_TAIL_OFFSET`.
        let motion_len = record_motion_upload(
            d,
            rdg,
            &mut self.motion,
            &self.deltas,
            targets.bindings_id,
            &mut upload.motion,
        )?;

        Ok((targets.tlas_id, targets.bindings_id, motion_len))
    }

    /// Upload dirty patches/clears/motion and record the GPU Compute update & compaction passes
    /// for standard KHR TLAS build / `ALLOW_UPDATE` refit fallback.
    pub(in crate::ray_scene) fn flush_to_gpu(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: FlushInput<'_>,
    ) -> Result<PreparedGpuTlas> {
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, input.frame_slot, input.pipelines)?;
        let dyn_topology_changed =
            self.dyn_count != self.prev_dyn_count || self.dyn_blas_hash != self.prev_dyn_blas_hash;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (_prev_clod_pos, clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(input.asset_blas_table, input.cam_in_origin);

        let static_count = (self.static_high_water - RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let total_count = dyn_count + static_count;

        let can_refit = !input.force_rebuild
            && !dyn_topology_changed
            && !clod_tier_shifted
            && total_count > 0
            && total_count == self.prev_tlas_count
            && self.consecutive_refits < 16;
        if can_refit {
            self.consecutive_refits += 1;
        } else {
            self.consecutive_refits = 0;
        }
        self.prev_tlas_count = total_count;

        let gpu = self.gpu.as_mut().unwrap();
        let (compact_tlas_bda, compact_tlas_handle) = {
            let cb = gpu.ensure_compact_tlas(d)?;
            (cb.device_address, cb.handle)
        };
        let upload = &gpu.uploads[input.frame_slot % MAX_FRAMES_IN_FLIGHT];
        let compact_id = rdg.track_buffer(compact_tlas_handle);

        // 4. Deterministically compact `[0..dyn_count)` + `[RAY_DYN_RESERVED..static_high_water)`
        //    into `compact_tlas_buf` (`GpuOnly`), resolving indirect `.ndag` static & deformed BLAS handles.
        let compact_pc = CompactPush {
            src_tlas_bda: gpu.tlas.device_address,
            dst_tlas_bda: compact_tlas_bda,
            bindings_bda: gpu.bindings.device_address,
            asset_blas_table_bda: input.asset_blas_table.map_or(0, |(bda, _, _)| bda),
            deform_blas_table_bda: input.deform_blas_table.map_or(0, |(bda, _)| bda),
            dyn_count,
            static_base: RAY_DYN_RESERVED as u32,
            static_count,
            max_slots: MAX_RAY_INSTANCES as u32,
            motion_len,
            clod_tier_count: input.asset_blas_table.map_or(1, |(_, _, t)| t),
            cam_x: clod_anchor_pos.x,
            cam_y: clod_anchor_pos.y,
            cam_z: clod_anchor_pos.z,
            _pad0: 0,
        };
        let mut compact_deps = vec![
            (tlas_id, RdgBufferUsage::ComputeStorageRead),
            (compact_id, RdgBufferUsage::ComputeStorageWrite),
            (bindings_id, RdgBufferUsage::ComputeStorageWrite),
        ];
        append_blas_table_deps(
            rdg,
            &mut compact_deps,
            input.asset_blas_table,
            input.deform_blas_table,
        );
        rdg.add_system(
            "RaySceneCompactPass",
            RdgQueue::AsyncCompute,
            vec![],
            compact_deps,
            GpuCommand::compute(
                input.pipelines.compact,
                &compact_pc,
                [total_count.max(1).div_ceil(64), 1, 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(tlas_id);
        rdg.mark_external_buffer_output(bindings_id);
        audit_pool_buffers(rdg, gpu, upload, &[compact_tlas_handle], &[])?;
        let bindings_bda = gpu.bindings.device_address;
        let bindings_handle = gpu.bindings.handle;

        Ok(PreparedGpuTlas {
            compact_tlas_bda,
            compact_tlas_handle,
            bindings_bda,
            bindings_handle,
            total_count,
            flags: self.surface_flags(),
            can_refit,
        })
    }
}
