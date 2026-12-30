//! NVIDIA Partitioned TLAS (PTLAS) dirty-partition emission (`VK_NV_partitioned_acceleration_structure`).
//!
//! Steady frames emit only `PTLAS_PARTITION_GLOBAL` dynamic slots plus the dirty static slots'
//! 128 m partitions (including incremental `aid_residents` updates for rebuilt `.ndag` assets).

use super::buffers::{SlotUpload, audit_pool_buffers, ensure_upload_buffer};
use super::gpu_ops::{FlushInput, append_blas_table_deps};
use super::{
    MAX_RAY_INSTANCES, PersistentRayPool, PreparedGpuPtlas, RAY_DYN_RESERVED, RAY_STATIC_CAPACITY,
};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_rhi::{BufferHandle, BufferUsage};
use engine_rhi_vulkan::{
    GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice,
    mega::{PTLAS_WRITE_INSTANCE_BYTES, PtlasConfig},
};
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PtlasEmitPush {
    src_tlas_bda: u64,
    dst_writes_bda: u64,
    dst_cmds_bda: u64,
    bindings_bda: u64,
    asset_blas_table_bda: u64,
    deform_blas_table_bda: u64,
    dirty_static_slots_bda: u64,
    dyn_emit_count: u32,
    static_emit_count: u32,
    static_base: u32,
    ptlas_dyn_cap: u32,
    partition_mask: u32,
    partition_shift: u32,
    max_slots: u32,
    motion_len: u32,
    clod_tier_count: u32,
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    _pad0: u32,
    _pad1: u32,
}
crate::assert_push_abi!(PtlasEmitPush => crate::shaders::RAY_SCENE_PTLAS_EMIT_COMP_PUSH_BYTES);

struct PtlasSlotBuffers {
    writes_handle: BufferHandle,
    writes_bda: u64,
    cmds_handle: BufferHandle,
    cmds_bda: u64,
}

fn ensure_ptlas_slot_buffers(
    d: &Arc<VulkanDevice>,
    upload: &mut SlotUpload,
    emit_total: u32,
) -> Result<PtlasSlotBuffers> {
    let writes_need = u64::from(emit_total.max(1)) * (PTLAS_WRITE_INSTANCE_BYTES as u64);
    ensure_upload_buffer(
        &mut upload.ptlas_writes,
        d,
        "PtlasWriteInstances",
        writes_need,
        4096,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuOnly,
    )?;
    if upload.ptlas_cmds.is_none() {
        upload.ptlas_cmds = Some(GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PtlasIndirectCmds",
            32,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::INDIRECT_BUFFER,
            MemoryLocation::GpuOnly,
        )?);
    }
    let writes_buf = upload.ptlas_writes.as_ref().unwrap();
    let cmds_buf = upload.ptlas_cmds.as_ref().unwrap();
    Ok(PtlasSlotBuffers {
        writes_handle: writes_buf.handle,
        writes_bda: writes_buf.device_address,
        cmds_handle: cmds_buf.handle,
        cmds_bda: cmds_buf.device_address,
    })
}

struct PtlasEmitArgs<'a, 'b> {
    tlas_id: RdgBufferId,
    bindings_id: RdgBufferId,
    ptlas_bufs: &'a PtlasSlotBuffers,
    dirty_static_buf: Option<(u64, BufferHandle)>,
    emit_counts: (u32, u32),
    partition: (u32, u32),
    motion_len: u32,
    clod_anchor_pos: glam::Vec3,
    ptlas_dyn_cap: u32,
    input: &'a FlushInput<'b>,
}

fn record_ptlas_emit_pass(
    rdg: &mut GpuSystemGraph,
    gpu: &super::buffers::RayGpuBuffers,
    args: PtlasEmitArgs<'_, '_>,
) {
    let (dyn_emit_count, static_emit_count) = args.emit_counts;
    let (partition_mask, partition_shift) = args.partition;
    let emit_total = dyn_emit_count + static_emit_count;
    let writes_id = rdg.track_buffer(args.ptlas_bufs.writes_handle);
    let cmds_id = rdg.track_buffer(args.ptlas_bufs.cmds_handle);

    let emit_pc = PtlasEmitPush {
        src_tlas_bda: gpu.tlas.device_address,
        dst_writes_bda: args.ptlas_bufs.writes_bda,
        dst_cmds_bda: args.ptlas_bufs.cmds_bda,
        bindings_bda: gpu.bindings.device_address,
        asset_blas_table_bda: args.input.asset_blas_table.map_or(0, |(bda, _, _)| bda),
        deform_blas_table_bda: args.input.deform_blas_table.map_or(0, |(bda, _)| bda),
        dirty_static_slots_bda: args.dirty_static_buf.map_or(0, |(bda, _)| bda),
        dyn_emit_count,
        static_emit_count,
        static_base: RAY_DYN_RESERVED as u32,
        ptlas_dyn_cap: args.ptlas_dyn_cap,
        partition_mask,
        partition_shift,
        max_slots: MAX_RAY_INSTANCES as u32,
        motion_len: args.motion_len,
        clod_tier_count: args.input.asset_blas_table.map_or(1, |(_, _, t)| t),
        cam_x: args.clod_anchor_pos.x,
        cam_y: args.clod_anchor_pos.y,
        cam_z: args.clod_anchor_pos.z,
        _pad0: 0,
        _pad1: 0,
    };
    let mut emit_deps = vec![
        (args.tlas_id, RdgBufferUsage::ComputeStorageRead),
        (writes_id, RdgBufferUsage::ComputeStorageWrite),
        (cmds_id, RdgBufferUsage::ComputeStorageWrite),
        (args.bindings_id, RdgBufferUsage::ComputeStorageWrite),
    ];
    append_blas_table_deps(
        rdg,
        &mut emit_deps,
        args.input.asset_blas_table,
        args.input.deform_blas_table,
    );
    if let Some((_, handle)) = args.dirty_static_buf {
        emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
    }
    rdg.add_system(
        "RayScenePtlasEmitPass",
        RdgQueue::AsyncCompute,
        vec![],
        emit_deps,
        GpuCommand::compute(
            args.input.pipelines.ptlas_emit,
            &emit_pc,
            [emit_total.max(1).div_ceil(64), 1, 1],
        ),
        false,
    );
    rdg.mark_external_buffer_output(args.tlas_id);
    rdg.mark_external_buffer_output(args.bindings_id);
}

impl PersistentRayPool {
    /// Growing the global partition changes static PTLAS indices. Rebuild once on either
    /// capacity increase and keep both bounds stable across smaller streaming cuts.
    pub(super) fn update_ptlas_config(&mut self) -> PtlasConfig {
        let need_dyn_cap = self
            .dyn_count
            .max(self.prev_dyn_count)
            .max(1024)
            .next_power_of_two()
            .min(RAY_DYN_RESERVED) as u32;
        let need_static_cap = (self.static_high_water - RAY_DYN_RESERVED)
            .max(2048)
            .next_power_of_two()
            .min(RAY_STATIC_CAPACITY) as u32;
        if need_dyn_cap > self.ptlas_dyn_cap || need_static_cap > self.ptlas_static_cap {
            self.ptlas_dyn_cap = self.ptlas_dyn_cap.max(need_dyn_cap);
            self.ptlas_static_cap = self.ptlas_static_cap.max(need_static_cap);
            self.ptlas_initialized = false;
        }
        PtlasConfig {
            instance_count: self.ptlas_dyn_cap + self.ptlas_static_cap,
            // The wrapped 128 m grid does not impose a density bound on any one cell.
            max_instance_per_partition: self.ptlas_static_cap,
            partition_count: if self.ptlas_static_cap > 4096 {
                256
            } else {
                64
            },
            max_instance_in_global_partition: self.ptlas_dyn_cap,
            fast_build: false,
        }
    }

    fn collect_ptlas_dirty_static(
        &mut self,
        d: &Arc<VulkanDevice>,
        flight_slot: usize,
        rebuilt_aids: &[u32],
    ) -> Result<Option<(u64, BufferHandle)>> {
        self.ptlas_dirty_static_scratch.clear();
        let base = RAY_DYN_RESERVED as u32;
        for p in &self.patches {
            let s = p.inst.id_and_mask & 0x00FF_FFFF;
            if s >= base {
                self.ptlas_dirty_static_scratch.push(s);
            }
        }
        for &s in &self.clear_slots {
            if s >= base {
                self.ptlas_dirty_static_scratch.push(s);
            }
        }
        // Incrementally dirty only the static slots belonging to `.ndag` assets whose
        // Cluster-BLAS rebuilt this frame (avoiding full-scene 50k-instance PTLAS rebuilds).
        // `slot_stamp[s] == patch_epoch` already marks every slot emitted from `patches` or
        // `clear_slots`, guaranteeing strictly unique instance indices in `PtlasWriteInstances`.
        let epoch = self.patch_epoch;
        for &aid in rebuilt_aids {
            let Some(res_list) = self.aid_residents.get(aid as usize) else {
                continue;
            };
            for &res_idx in res_list {
                for r in &self.residents[res_idx as usize].ranges {
                    for slot in r.clone() {
                        let s = slot as u32;
                        if self.slot_stamp[slot] == epoch
                            || self.wind_hidden_static.contains_key(&s)
                        {
                            continue;
                        }
                        self.slot_stamp[slot] = epoch;
                        self.ptlas_dirty_static_scratch.push(s);
                    }
                }
            }
        }
        if self.ptlas_dirty_static_scratch.is_empty() {
            return Ok(None);
        }
        let upload = &mut self.gpu.as_mut().unwrap().uploads[flight_slot];
        let bytes = bytemuck::cast_slice::<_, u8>(&self.ptlas_dirty_static_scratch);
        let buf = ensure_upload_buffer(
            &mut upload.ptlas_dirty_static,
            d,
            "PtlasDirtyStaticSlots",
            bytes.len() as u64,
            1024,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        buf.write_mapped(0, bytes)?;
        Ok(Some((buf.device_address, buf.handle)))
    }

    /// Upload dirty patches/clears/motion and emit 128m spatial-partitioned PTLAS writes/commands
    /// (`VK_NV_partitioned_acceleration_structure`). Steady frames touch ONLY `PTLAS_PARTITION_GLOBAL`
    /// plus the dirty static slots' 128m partitions!
    pub(in crate::ray_scene) fn flush_to_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: FlushInput<'_>,
    ) -> Result<PreparedGpuPtlas> {
        let prev_dyn = self.prev_dyn_count;
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, input.frame_slot, input.pipelines)?;
        let config = self.update_ptlas_config();
        let partition_shift = config.partition_count.ilog2() / 2;
        let partition_mask = (1 << partition_shift) - 1;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(input.asset_blas_table, input.cam_in_origin);

        let static_count = (self.static_high_water - RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let force_rebuild = !self.ptlas_initialized || input.force_rebuild || clod_tier_shifted;
        self.ptlas_initialized = true;

        let flight_slot = input.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let (dyn_emit_count, static_emit_count, dirty_static_buf) = if force_rebuild {
            (dyn_count, static_count, None)
        } else {
            let dirty_buf = self.collect_ptlas_dirty_static(d, flight_slot, input.rebuilt_aids)?;
            (
                dyn_count.max(prev_dyn as u32),
                self.ptlas_dirty_static_scratch.len() as u32,
                dirty_buf,
            )
        };

        let emit_total = dyn_emit_count + static_emit_count;
        let ptlas_bufs = ensure_ptlas_slot_buffers(
            d,
            &mut self.gpu.as_mut().unwrap().uploads[flight_slot],
            emit_total,
        )?;
        let gpu = self.gpu.as_ref().unwrap();
        let upload = &gpu.uploads[flight_slot];
        record_ptlas_emit_pass(
            rdg,
            gpu,
            PtlasEmitArgs {
                tlas_id,
                bindings_id,
                ptlas_bufs: &ptlas_bufs,
                dirty_static_buf,
                emit_counts: (dyn_emit_count, static_emit_count),
                partition: (partition_mask, partition_shift),
                motion_len,
                clod_anchor_pos,
                ptlas_dyn_cap: self.ptlas_dyn_cap,
                input: &input,
            },
        );

        let dirty_handle = upload.ptlas_dirty_static.as_ref().map(|b| b.handle);
        audit_pool_buffers(
            rdg,
            gpu,
            upload,
            &[ptlas_bufs.writes_handle, ptlas_bufs.cmds_handle],
            dirty_handle.as_slice(),
        )?;

        Ok(PreparedGpuPtlas {
            config,
            cmds_bda: ptlas_bufs.cmds_bda,
            count_bda: ptlas_bufs.cmds_bda + 24,
            cmds_handle: ptlas_bufs.cmds_handle,
            writes_handle: ptlas_bufs.writes_handle,
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            flags: self.surface_flags(),
            force_rebuild,
        })
    }
}
