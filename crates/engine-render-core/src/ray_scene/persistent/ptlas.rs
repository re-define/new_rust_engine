//! NVIDIA Partitioned TLAS (PTLAS) dirty-partition emission (`VK_NV_partitioned_acceleration_structure`).
//!
//! Steady frames emit only `PTLAS_PARTITION_GLOBAL` dynamic slots plus dirty static slots in 128 m
//! spatial partitions, routing BLAS-only `rebuilt_aids` updates and 16 m CLOD shell crossings
//! through compact 16 B `OP_TYPE_UPDATE_INSTANCE` commands instead of full `src_as = 0` rebuilds.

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
    mega::{PTLAS_INDIRECT_COMMAND_BYTES, PTLAS_WRITE_INSTANCE_BYTES, PtlasConfig},
};
use std::sync::Arc;

const PTLAS_CELL_SIZE_M: f32 = 128.0;
const PTLAS_UPDATE_INSTANCE_BYTES: u64 = 16;
const PTLAS_DEFAULT_MAX_PARTITIONS: u32 = 65_792;
const PTLAS_CMD_COUNT_OFFSET: u64 = (2 * PTLAS_INDIRECT_COMMAND_BYTES) as u64;

#[inline]
fn ptlas_partition_index(x: f32, z: f32, mask: u32, shift: u32) -> u32 {
    let cx = (x * (1.0 / PTLAS_CELL_SIZE_M)).floor() as i32;
    let cz = (z * (1.0 / PTLAS_CELL_SIZE_M)).floor() as i32;
    let px = (cx as u32) & mask;
    let pz = (cz as u32) & mask;
    (pz << shift) | px
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PtlasEmitPush {
    src_tlas_bda: u64,
    dst_writes_bda: u64,
    dst_updates_bda: u64,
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
    prev_cam_x: f32,
    prev_cam_y: f32,
    prev_cam_z: f32,
    mode_flags: u32,
}
crate::assert_push_abi!(PtlasEmitPush => crate::shaders::RAY_SCENE_PTLAS_EMIT_COMP_PUSH_BYTES);

struct PtlasSlotBuffers {
    writes_handle: BufferHandle,
    writes_bda: u64,
    updates_handle: BufferHandle,
    updates_bda: u64,
    cmds_handle: BufferHandle,
    cmds_bda: u64,
}

fn ensure_ptlas_slot_buffers(
    d: &Arc<VulkanDevice>,
    upload: &mut SlotUpload,
    write_total: u32,
    update_cap: u32,
) -> Result<PtlasSlotBuffers> {
    let writes_need = u64::from(write_total.max(1)) * (PTLAS_WRITE_INSTANCE_BYTES as u64);
    ensure_upload_buffer(
        &mut upload.ptlas_writes,
        d,
        "PtlasWriteInstances",
        writes_need,
        4096,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuOnly,
    )?;
    let updates_need = u64::from(update_cap.max(1)) * PTLAS_UPDATE_INSTANCE_BYTES;
    ensure_upload_buffer(
        &mut upload.ptlas_updates,
        d,
        "PtlasUpdateInstances",
        updates_need,
        4096,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuOnly,
    )?;
    if upload.ptlas_cmds.is_none() {
        upload.ptlas_cmds = Some(GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "PtlasIndirectCmds",
            64,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::INDIRECT_BUFFER,
            MemoryLocation::GpuOnly,
        )?);
    }
    let writes_buf = upload.ptlas_writes.as_ref().unwrap();
    let updates_buf = upload.ptlas_updates.as_ref().unwrap();
    let cmds_buf = upload.ptlas_cmds.as_ref().unwrap();
    Ok(PtlasSlotBuffers {
        writes_handle: writes_buf.handle,
        writes_bda: writes_buf.device_address,
        updates_handle: updates_buf.handle,
        updates_bda: updates_buf.device_address,
        cmds_handle: cmds_buf.handle,
        cmds_bda: cmds_buf.device_address,
    })
}

#[derive(Clone, Copy)]
enum PtlasUpdatePass {
    None,
    BlasSlots {
        count: u32,
        slots_bda: u64,
        slots_handle: BufferHandle,
    },
    ClodDiffScan {
        static_count: u32,
        skip_mask: Option<(u64, BufferHandle)>,
    },
}

struct PtlasEmitArgs<'a, 'b> {
    tlas_id: RdgBufferId,
    bindings_id: RdgBufferId,
    ptlas_bufs: &'a PtlasSlotBuffers,
    dirty_static_buf: Option<(u64, BufferHandle)>,
    update_pass: PtlasUpdatePass,
    emit_counts: (u32, u32),
    partition: (u32, u32),
    motion_len: u32,
    prev_clod_pos: glam::Vec3,
    clod_anchor_pos: glam::Vec3,
    ptlas_dyn_cap: u32,
    input: &'a FlushInput<'b>,
}

fn record_ptlas_emit_passes(
    rdg: &mut GpuSystemGraph,
    gpu: &super::buffers::RayGpuBuffers,
    args: PtlasEmitArgs<'_, '_>,
) {
    let (dyn_emit_count, static_emit_count) = args.emit_counts;
    let (partition_mask, partition_shift) = args.partition;
    let emit_total = dyn_emit_count + static_emit_count;
    let writes_id = rdg.track_buffer(args.ptlas_bufs.writes_handle);
    let updates_id = rdg.track_buffer(args.ptlas_bufs.updates_handle);
    let cmds_id = rdg.track_buffer(args.ptlas_bufs.cmds_handle);
    let clod_tier_count = args.input.asset_blas_table.map_or(1, |(_, _, t)| t);

    let emit_pc = PtlasEmitPush {
        src_tlas_bda: gpu.tlas.device_address,
        dst_writes_bda: args.ptlas_bufs.writes_bda,
        dst_updates_bda: args.ptlas_bufs.updates_bda,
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
        clod_tier_count,
        cam_x: args.clod_anchor_pos.x,
        cam_y: args.clod_anchor_pos.y,
        cam_z: args.clod_anchor_pos.z,
        prev_cam_x: args.prev_clod_pos.x,
        prev_cam_y: args.prev_clod_pos.y,
        prev_cam_z: args.prev_clod_pos.z,
        mode_flags: 0,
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

    let (pass_name, mode_flags, work_count, aux_bda, aux_handle) = match args.update_pass {
        PtlasUpdatePass::None => {
            rdg.mark_external_buffer_output(args.tlas_id);
            rdg.mark_external_buffer_output(args.bindings_id);
            return;
        }
        PtlasUpdatePass::BlasSlots {
            count,
            slots_bda,
            slots_handle,
        } => (
            "RayScenePtlasBlasUpdatePass",
            1u32,
            count,
            slots_bda,
            Some(slots_handle),
        ),
        PtlasUpdatePass::ClodDiffScan {
            static_count,
            skip_mask,
        } => (
            "RayScenePtlasClodUpdatePass",
            2u32,
            static_count,
            skip_mask.map_or(0, |(bda, _)| bda),
            skip_mask.map(|(_, h)| h),
        ),
    };
    let update_pc = PtlasEmitPush {
        dirty_static_slots_bda: aux_bda,
        dyn_emit_count: 0,
        static_emit_count: work_count,
        mode_flags,
        ..emit_pc
    };
    let mut update_deps = vec![
        (args.tlas_id, RdgBufferUsage::ComputeStorageRead),
        (updates_id, RdgBufferUsage::ComputeStorageWrite),
        (cmds_id, RdgBufferUsage::ComputeStorageReadWrite),
    ];
    append_blas_table_deps(
        rdg,
        &mut update_deps,
        args.input.asset_blas_table,
        args.input.deform_blas_table,
    );
    if let Some(handle) = aux_handle {
        update_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
    }
    rdg.add_system(
        pass_name,
        RdgQueue::AsyncCompute,
        vec![],
        update_deps,
        GpuCommand::compute(
            args.input.pipelines.ptlas_emit,
            &update_pc,
            [work_count.max(1).div_ceil(64), 1, 1],
        ),
        false,
    );
    rdg.mark_external_buffer_output(args.tlas_id);
    rdg.mark_external_buffer_output(args.bindings_id);
}

fn choose_partition_count(static_cap: u32, dyn_cap: u32, max_partition_count: u32) -> u32 {
    let desired = if static_cap > 4_096 { 256 } else { 64 };
    let budget = max_partition_count.saturating_sub(dyn_cap);
    for cand in [256u32, 64, 16, 4, 1] {
        if cand <= desired && cand <= budget {
            return cand;
        }
    }
    1
}

struct PtlasIncrementalPlan {
    dirty_buf: Option<(u64, BufferHandle)>,
    update_pass: PtlasUpdatePass,
    update_cap: u32,
}

impl PersistentRayPool {
    /// Track static transforms and collect incremental writes together. Steady frames
    /// with only dynamic patches skip both scans of the staging array.
    pub(super) fn sync_static_partition_tracking(&mut self) {
        self.ptlas_dirty_static_scratch.clear();
        if self.patches.len() == self.dyn_count
            && self.static_slot_xz.len() + RAY_DYN_RESERVED >= self.static_high_water
        {
            return;
        }
        let static_len = self.static_high_water.saturating_sub(RAY_DYN_RESERVED);
        let has_grid = self.ptlas_partition_count > 0;
        let (mask, shift) = if has_grid {
            let s = self.ptlas_partition_count.ilog2() / 2;
            ((1u32 << s) - 1, s)
        } else {
            (0, 0)
        };
        if static_len > self.static_slot_xz.len() {
            let added = static_len - self.static_slot_xz.len();
            self.static_slot_xz.resize(static_len, [0.0, 0.0]);
            if has_grid {
                self.static_slot_part.resize(static_len, 0);
                self.partition_counts[0] = self.partition_counts[0].saturating_add(added as u32);
            }
        }
        for p in &self.patches {
            let slot = (p.inst.id_and_mask & 0x00FF_FFFF) as usize;
            if slot < RAY_DYN_RESERVED {
                continue;
            }
            let idx = slot - RAY_DYN_RESERVED;
            if idx >= self.static_slot_xz.len() {
                let added = idx + 1 - self.static_slot_xz.len();
                self.static_slot_xz.resize(idx + 1, [0.0, 0.0]);
                if has_grid {
                    self.static_slot_part.resize(idx + 1, 0);
                    self.partition_counts[0] =
                        self.partition_counts[0].saturating_add(added as u32);
                }
            }
            let xz = [p.inst.transform[3], p.inst.transform[11]];
            self.static_slot_xz[idx] = xz;
            if has_grid {
                self.ptlas_dirty_static_scratch.push(slot as u32);
                let new_part = ptlas_partition_index(xz[0], xz[1], mask, shift) as u16;
                let old_part = self.static_slot_part[idx];
                if new_part != old_part {
                    self.partition_counts[old_part as usize] -= 1;
                    self.partition_counts[new_part as usize] += 1;
                    self.static_slot_part[idx] = new_part;
                }
            }
        }
    }

    fn rebuild_partition_histogram(&mut self, partition_count: u32) {
        let shift = partition_count.ilog2() / 2;
        let mask = (1u32 << shift) - 1;
        self.partition_counts.clear();
        self.partition_counts.resize(partition_count as usize, 0);
        self.static_slot_part.clear();
        self.static_slot_part.reserve(self.static_slot_xz.len());
        for &[x, z] in &self.static_slot_xz {
            let part = ptlas_partition_index(x, z, mask, shift);
            self.partition_counts[part as usize] += 1;
            self.static_slot_part.push(part as u16);
        }
        self.ptlas_partition_count = partition_count;
    }

    #[cfg(test)]
    pub(super) fn update_ptlas_config(&mut self) -> PtlasConfig {
        self.update_ptlas_config_with_limit(PTLAS_DEFAULT_MAX_PARTITIONS)
    }

    /// Growing the global partition, static capacity, partition grid, or peak cell occupancy
    /// triggers one clean rebuild while keeping tight bounds across steady streaming frames.
    pub(super) fn update_ptlas_config_with_limit(
        &mut self,
        max_partition_count: u32,
    ) -> PtlasConfig {
        let need_dyn_cap = self
            .dyn_count
            .max(self.prev_dyn_count)
            .max(1024)
            .next_multiple_of(1024)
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
        let partition_count = choose_partition_count(
            self.ptlas_static_cap,
            self.ptlas_dyn_cap,
            max_partition_count,
        );
        if partition_count != self.ptlas_partition_count {
            self.rebuild_partition_histogram(partition_count);
            self.ptlas_initialized = false;
        }
        let peak = self.partition_counts.iter().copied().max().unwrap_or(0);
        let need_max_per_part = peak
            .next_multiple_of(512)
            .max(512)
            .min(self.ptlas_static_cap);
        if need_max_per_part > self.ptlas_max_per_part {
            self.ptlas_max_per_part = need_max_per_part;
            self.ptlas_initialized = false;
        }
        PtlasConfig {
            instance_count: self.ptlas_dyn_cap + self.ptlas_static_cap,
            max_instance_per_partition: self.ptlas_max_per_part.min(self.ptlas_static_cap),
            partition_count,
            max_instance_in_global_partition: self.ptlas_dyn_cap,
            fast_build: false,
        }
    }

    fn collect_rebuilt_aid_slots(&mut self, rebuilt_aids: &[u32], into_writes: bool) {
        let epoch = self.patch_epoch;
        for &aid in rebuilt_aids {
            let Some(res_list) = self.aid_residents.get(aid as usize) else {
                continue;
            };
            for &res_idx in res_list {
                for r in &self.residents[res_idx as usize].ranges {
                    for slot in r.clone() {
                        let s = slot as u32;
                        if self.slot_stamp[slot - RAY_DYN_RESERVED] == epoch
                            || self.wind_hidden_static.contains_key(&s)
                        {
                            continue;
                        }
                        self.slot_stamp[slot - RAY_DYN_RESERVED] = epoch;
                        if into_writes {
                            self.ptlas_dirty_static_scratch.push(s);
                        } else {
                            self.ptlas_update_static_scratch.push(s);
                        }
                    }
                }
            }
        }
    }

    fn collect_ptlas_incremental(
        &mut self,
        d: &Arc<VulkanDevice>,
        flight_slot: usize,
        rebuilt_aids: &[u32],
        clod_diff_active: bool,
        static_count: u32,
    ) -> Result<PtlasIncrementalPlan> {
        self.ptlas_update_static_scratch.clear();
        let base = RAY_DYN_RESERVED as u32;
        for &s in &self.clear_slots {
            if s >= base {
                self.ptlas_dirty_static_scratch.push(s);
            }
        }
        // On CLOD-shifted frames, route `rebuilt_aids` through WRITE_INSTANCE so the GPU CLOD diff
        // pass can skip them via `skip_mask` (their old BLAS in `asset_blas_table` was already
        // overwritten this frame). On all steady frames, route `rebuilt_aids` through 16 B
        // `OP_TYPE_UPDATE_INSTANCE` (6.5x smaller than 104 B WRITE_INSTANCE, strictly disjoint!).
        self.collect_rebuilt_aid_slots(rebuilt_aids, clod_diff_active);

        let upload = &mut self.gpu.as_mut().unwrap().uploads[flight_slot];
        let dirty_buf = if !self.ptlas_dirty_static_scratch.is_empty() {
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
            Some((buf.device_address, buf.handle))
        } else {
            None
        };

        if clod_diff_active {
            let skip_mask = if !self.ptlas_dirty_static_scratch.is_empty() {
                let words = (static_count as usize).div_ceil(32);
                self.ptlas_update_static_scratch.resize(words, 0);
                for &s in &self.ptlas_dirty_static_scratch {
                    let rel = (s - base) as usize;
                    if rel < static_count as usize {
                        self.ptlas_update_static_scratch[rel >> 5] |= 1u32 << (rel & 31);
                    }
                }
                let bytes = bytemuck::cast_slice::<_, u8>(&self.ptlas_update_static_scratch);
                let buf = ensure_upload_buffer(
                    &mut upload.ptlas_update_slots,
                    d,
                    "PtlasClodSkipMask",
                    bytes.len() as u64,
                    1024,
                    BufferUsage::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?;
                buf.write_mapped(0, bytes)?;
                Some((buf.device_address, buf.handle))
            } else {
                None
            };
            return Ok(PtlasIncrementalPlan {
                dirty_buf,
                update_pass: PtlasUpdatePass::ClodDiffScan {
                    static_count,
                    skip_mask,
                },
                update_cap: static_count,
            });
        }

        if !self.ptlas_update_static_scratch.is_empty() {
            let count = self.ptlas_update_static_scratch.len() as u32;
            let bytes = bytemuck::cast_slice::<_, u8>(&self.ptlas_update_static_scratch);
            let buf = ensure_upload_buffer(
                &mut upload.ptlas_update_slots,
                d,
                "PtlasUpdateStaticSlots",
                bytes.len() as u64,
                1024,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?;
            buf.write_mapped(0, bytes)?;
            return Ok(PtlasIncrementalPlan {
                dirty_buf,
                update_pass: PtlasUpdatePass::BlasSlots {
                    count,
                    slots_bda: buf.device_address,
                    slots_handle: buf.handle,
                },
                update_cap: count,
            });
        }

        Ok(PtlasIncrementalPlan {
            dirty_buf,
            update_pass: PtlasUpdatePass::None,
            update_cap: 0,
        })
    }

    /// Upload dirty patches/clears/motion and emit 128 m spatial-partitioned PTLAS writes/updates
    /// (`VK_NV_partitioned_acceleration_structure`). Eliminates full `src_as = 0` rebuilds on 16 m
    /// CLOD crossings once initialized and routes BLAS-only updates through 16 B `UPDATE_INSTANCE`.
    pub(in crate::ray_scene) fn flush_to_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: FlushInput<'_>,
    ) -> Result<PreparedGpuPtlas> {
        let prev_dyn = self.prev_dyn_count;
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, input.frame_slot, input.pipelines)?;
        let max_partitions = d
            .ptlas_device()
            .map_or(PTLAS_DEFAULT_MAX_PARTITIONS, |p| p.max_partition_count);
        let config = self.update_ptlas_config_with_limit(max_partitions);
        let partition_shift = config.partition_count.ilog2() / 2;
        let partition_mask = (1 << partition_shift) - 1;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (prev_clod_pos, clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(input.asset_blas_table, input.cam_in_origin);

        let static_count = (self.static_high_water - RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let force_rebuild = !self.ptlas_initialized || input.force_rebuild;
        self.ptlas_initialized = true;

        let flight_slot = input.frame_slot % MAX_FRAMES_IN_FLIGHT;
        let (dyn_emit_count, static_emit_count, dirty_static_buf, update_pass, update_cap) =
            if force_rebuild {
                (dyn_count, static_count, None, PtlasUpdatePass::None, 0)
            } else {
                let clod_diff_active = clod_tier_shifted
                    && static_count > 0
                    && input.asset_blas_table.is_some_and(|(_, _, t)| t >= 3);
                let plan = self.collect_ptlas_incremental(
                    d,
                    flight_slot,
                    input.rebuilt_aids,
                    clod_diff_active,
                    static_count,
                )?;
                let dirty_buf = plan.dirty_buf;
                let update_pass = plan.update_pass;
                let update_cap = plan.update_cap;
                (
                    dyn_count.max(prev_dyn as u32),
                    self.ptlas_dirty_static_scratch.len() as u32,
                    dirty_buf,
                    update_pass,
                    update_cap,
                )
            };

        let emit_total = dyn_emit_count + static_emit_count;
        let ptlas_bufs = ensure_ptlas_slot_buffers(
            d,
            &mut self.gpu.as_mut().unwrap().uploads[flight_slot],
            emit_total,
            update_cap,
        )?;
        let gpu = self.gpu.as_ref().unwrap();
        let upload = &gpu.uploads[flight_slot];
        record_ptlas_emit_passes(
            rdg,
            gpu,
            PtlasEmitArgs {
                tlas_id,
                bindings_id,
                ptlas_bufs: &ptlas_bufs,
                dirty_static_buf,
                update_pass,
                emit_counts: (dyn_emit_count, static_emit_count),
                partition: (partition_mask, partition_shift),
                motion_len,
                prev_clod_pos,
                clod_anchor_pos,
                ptlas_dyn_cap: self.ptlas_dyn_cap,
                input: &input,
            },
        );

        let mut extra_ro = Vec::with_capacity(2);
        if let Some(b) = &upload.ptlas_dirty_static {
            extra_ro.push(b.handle);
        }
        if let Some(b) = &upload.ptlas_update_slots {
            extra_ro.push(b.handle);
        }
        audit_pool_buffers(
            rdg,
            gpu,
            upload,
            &[
                ptlas_bufs.writes_handle,
                ptlas_bufs.updates_handle,
                ptlas_bufs.cmds_handle,
            ],
            &extra_ro,
        )?;

        Ok(PreparedGpuPtlas {
            config,
            cmds_bda: ptlas_bufs.cmds_bda,
            count_bda: ptlas_bufs.cmds_bda + PTLAS_CMD_COUNT_OFFSET,
            cmds_handle: ptlas_bufs.cmds_handle,
            writes_handle: ptlas_bufs.writes_handle,
            updates_handle: (!matches!(update_pass, PtlasUpdatePass::None))
                .then_some(ptlas_bufs.updates_handle),
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            flags: self.surface_flags(),
            force_rebuild,
        })
    }
}
