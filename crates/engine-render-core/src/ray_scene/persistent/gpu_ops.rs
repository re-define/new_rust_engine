//! GPU compute dispatch orchestration for persistent ray-slot patching, TLAS compaction,
//! and NVIDIA Partitioned TLAS (PTLAS) dirty-partition emission.

use super::*;
use anyhow::ensure;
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

impl PersistentRayPool {
    fn resolve_clod_anchor(
        &mut self,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        cam_in_origin: glam::Vec3,
    ) -> (glam::Vec3, bool) {
        if asset_blas_table.is_some_and(|(_, _, t)| t >= 3) {
            const CELL_M: f32 = 16.0;
            let cell = [
                (cam_in_origin.x / CELL_M).floor() as i32,
                (cam_in_origin.y / CELL_M).floor() as i32,
                (cam_in_origin.z / CELL_M).floor() as i32,
            ];
            let shifted = self.last_clod_anchor != Some(cell);
            self.last_clod_anchor = Some(cell);
            (
                glam::Vec3::new(
                    (cell[0] as f32 + 0.5) * CELL_M,
                    (cell[1] as f32 + 0.5) * CELL_M,
                    (cell[2] as f32 + 0.5) * CELL_M,
                ),
                shifted,
            )
        } else {
            (cam_in_origin, false)
        }
    }

    /// Shared steps 1-3: upload and dispatch `RaySceneClearPass`, `RayScenePatchPass`, and `RaySceneMotionUpload`.
    /// Returns `(tlas_id, bindings_id, motion_len)`.
    fn flush_patches_and_motion(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
    ) -> Result<(crate::RdgBufferId, crate::RdgBufferId, u32)> {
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
        let tlas_id = rdg.track_buffer(gpu.tlas.handle);
        let bindings_id = rdg.track_buffer(gpu.bindings.handle);

        // 1. Clear retired static/dynamic slots (`blas = 0`) in GpuOnly VRAM first.
        if !self.clear_slots.is_empty() {
            let bytes = bytemuck::cast_slice::<_, u8>(&self.clear_slots);
            let need = bytes.len() as u64;
            if upload.clears.as_ref().is_none_or(|b| b.size < need) {
                upload.clears = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayClearUpload",
                    need.max(1024).next_power_of_two(),
                    BufferUsage::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.clears.as_mut().unwrap();
            buf.write_mapped(0, bytes)?;
            let clear_id = rdg.track_buffer(buf.handle);
            let pc = ClearPush {
                slots_bda: buf.device_address,
                tlas_bda: gpu.tlas.device_address,
                count: self.clear_slots.len() as u32,
                max_slots: MAX_RAY_INSTANCES as u32,
            };
            rdg.add_system(
                "RaySceneClearPass",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (clear_id, RdgBufferUsage::ComputeStorageRead),
                    (tlas_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::compute(pipelines.clear, &pc, [pc.count.div_ceil(64), 1, 1]),
                false,
            );
        }

        // 2. Scatter deduplicated dirty `RayPatch`es into GpuOnly VRAM.
        if !self.patches.is_empty() {
            let bytes = bytemuck::cast_slice::<_, u8>(&self.patches);
            let need = bytes.len() as u64;
            if upload.patches.as_ref().is_none_or(|b| b.size < need) {
                upload.patches = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayPatchUpload",
                    need.max(4096).next_power_of_two(),
                    BufferUsage::STORAGE_BUFFER,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.patches.as_mut().unwrap();
            buf.write_mapped(0, bytes)?;
            let patch_id = rdg.track_buffer(buf.handle);
            let pc = PatchPush {
                patches_bda: buf.device_address,
                tlas_bda: gpu.tlas.device_address,
                bindings_bda: gpu.bindings.device_address,
                count: self.patches.len() as u32,
                max_slots: MAX_RAY_INSTANCES as u32,
            };
            rdg.add_system(
                "RayScenePatchPass",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (patch_id, RdgBufferUsage::ComputeStorageRead),
                    (tlas_id, RdgBufferUsage::ComputeStorageWrite),
                    (bindings_id, RdgBufferUsage::ComputeStorageWrite),
                ],
                GpuCommand::compute(pipelines.patch, &pc, [pc.count.div_ceil(64), 1, 1]),
                false,
            );
        }

        // 3. Copy compact dynamic motion index/delta tail into `bindings_buf` at fixed `MOTION_TAIL_OFFSET`.
        self.motion.resize(self.motion.len().next_multiple_of(4), 0);
        let motion_len = self.motion.len() as u32;
        if !self.motion.is_empty() {
            let idx_bytes = bytemuck::cast_slice::<_, u8>(&self.motion);
            let delta_bytes = bytemuck::cast_slice::<_, u8>(&self.deltas);
            let total_motion = (idx_bytes.len() + delta_bytes.len()) as u64;
            ensure!(
                total_motion <= MOTION_TAIL_CAPACITY,
                "RayScene dynamic motion tail {} exceeds capacity {}",
                total_motion,
                MOTION_TAIL_CAPACITY
            );
            if upload.motion.as_ref().is_none_or(|b| b.size < total_motion) {
                upload.motion = Some(GpuBuffer::new(
                    Arc::clone(d),
                    MemoryClass::RayTracing,
                    "RayMotionUpload",
                    total_motion.max(4096).next_power_of_two(),
                    BufferUsage::TRANSFER_SRC,
                    MemoryLocation::CpuToGpu,
                )?);
            }
            let buf = upload.motion.as_mut().unwrap();
            buf.write_mapped(0, idx_bytes)?;
            if !delta_bytes.is_empty() {
                buf.write_mapped(idx_bytes.len(), delta_bytes)?;
            }
            let src_id = rdg.track_buffer(buf.handle);
            rdg.copy_buffer_range(
                "RaySceneMotionUpload",
                RdgQueue::AsyncCompute,
                src_id,
                0,
                bindings_id,
                MOTION_TAIL_OFFSET,
                total_motion,
            );
        }

        Ok((tlas_id, bindings_id, motion_len))
    }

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

    /// Upload dirty patches/clears/motion and emit 128m spatial-partitioned PTLAS writes/commands
    /// (`VK_NV_partitioned_acceleration_structure`). Steady frames touch ONLY `PTLAS_PARTITION_GLOBAL`
    /// plus the dirty static slots' 128m partitions!
    #[allow(clippy::too_many_arguments)]
    pub(in crate::ray_scene) fn flush_to_ptlas(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
        force_full_rebuild: bool,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        deform_blas_table: Option<(u64, BufferHandle)>,
        cam_in_origin: glam::Vec3,
    ) -> Result<PreparedGpuPtlas> {
        let prev_dyn = self.prev_dyn_count;
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, frame_slot, pipelines)?;
        let config = self.update_ptlas_config();
        let partition_shift = config.partition_count.ilog2() / 2;
        let partition_mask = (1 << partition_shift) - 1;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(asset_blas_table, cam_in_origin);

        let static_count = (self.static_high_water - RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let force_rebuild = !self.ptlas_initialized || force_full_rebuild || clod_tier_shifted;
        self.ptlas_initialized = true;

        let (dyn_emit_count, static_emit_count, dirty_static_buf) = if force_rebuild {
            (dyn_count, static_count, None)
        } else {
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
            let gpu = self.gpu.as_mut().unwrap();
            let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
            let dirty_buf = if !self.ptlas_dirty_static_scratch.is_empty() {
                let bytes = bytemuck::cast_slice::<_, u8>(&self.ptlas_dirty_static_scratch);
                let need = bytes.len() as u64;
                if upload
                    .ptlas_dirty_static
                    .as_ref()
                    .is_none_or(|b| b.size < need)
                {
                    upload.ptlas_dirty_static = Some(GpuBuffer::new(
                        Arc::clone(d),
                        MemoryClass::RayTracing,
                        "PtlasDirtyStaticSlots",
                        need.max(1024).next_power_of_two(),
                        BufferUsage::STORAGE_BUFFER,
                        MemoryLocation::CpuToGpu,
                    )?);
                }
                let b = upload.ptlas_dirty_static.as_mut().unwrap();
                b.write_mapped(0, bytes)?;
                Some((b.device_address, b.handle))
            } else {
                None
            };
            (
                dyn_count.max(prev_dyn as u32),
                self.ptlas_dirty_static_scratch.len() as u32,
                dirty_buf,
            )
        };

        let emit_total = dyn_emit_count + static_emit_count;
        let gpu = self.gpu.as_mut().unwrap();
        let upload = &mut gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let writes_need =
            (u64::from(emit_total.max(1))) * (std::mem::size_of::<PtlasWriteInstance>() as u64);
        if upload
            .ptlas_writes
            .as_ref()
            .is_none_or(|b| b.size < writes_need)
        {
            upload.ptlas_writes = Some(GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "PtlasWriteInstances",
                writes_need.max(4096).next_power_of_two(),
                BufferUsage::STORAGE_BUFFER
                    | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::GpuOnly,
            )?);
        }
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
        let writes_id = rdg.track_buffer(writes_buf.handle);
        let cmds_id = rdg.track_buffer(cmds_buf.handle);

        let emit_pc = PtlasEmitPush {
            src_tlas_bda: gpu.tlas.device_address,
            dst_writes_bda: writes_buf.device_address,
            dst_cmds_bda: cmds_buf.device_address,
            bindings_bda: gpu.bindings.device_address,
            asset_blas_table_bda: asset_blas_table.map_or(0, |(bda, _, _)| bda),
            deform_blas_table_bda: deform_blas_table.map_or(0, |(bda, _)| bda),
            dirty_static_slots_bda: dirty_static_buf.map_or(0, |(bda, _)| bda),
            dyn_emit_count,
            static_emit_count,
            static_base: RAY_DYN_RESERVED as u32,
            ptlas_dyn_cap: self.ptlas_dyn_cap,
            partition_mask,
            partition_shift,
            max_slots: MAX_RAY_INSTANCES as u32,
            motion_len,
            clod_tier_count: asset_blas_table.map_or(1, |(_, _, t)| t),
            cam_x: clod_anchor_pos.x,
            cam_y: clod_anchor_pos.y,
            cam_z: clod_anchor_pos.z,
            _pad0: 0,
            _pad1: 0,
        };
        let mut emit_deps = vec![
            (tlas_id, RdgBufferUsage::ComputeStorageRead),
            (writes_id, RdgBufferUsage::ComputeStorageWrite),
            (cmds_id, RdgBufferUsage::ComputeStorageWrite),
            (bindings_id, RdgBufferUsage::ComputeStorageWrite),
        ];
        if let Some((_, handle, _)) = asset_blas_table {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = deform_blas_table {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = dirty_static_buf {
            emit_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        rdg.add_system(
            "RayScenePtlasEmitPass",
            RdgQueue::AsyncCompute,
            vec![],
            emit_deps,
            GpuCommand::compute(
                pipelines.ptlas_emit,
                &emit_pc,
                [emit_total.max(1).div_ceil(64), 1, 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(tlas_id);
        rdg.mark_external_buffer_output(bindings_id);

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "PersistentRayPool", "Graphics");
            frame.audit_buffer(gpu.tlas.handle, site, true)?;
            frame.audit_buffer(gpu.bindings.handle, site, true)?;
            frame.audit_buffer(writes_buf.handle, site, true)?;
            frame.audit_buffer(cmds_buf.handle, site, true)?;
            if let Some(b) = &upload.patches {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.clears {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.motion {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.ptlas_dirty_static {
                frame.audit_buffer(b.handle, site, false)?;
            }
        }

        Ok(PreparedGpuPtlas {
            config,
            cmds_bda: cmds_buf.device_address,
            count_bda: cmds_buf.device_address + 24,
            cmds_handle: cmds_buf.handle,
            writes_handle: writes_buf.handle,
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            needs_coverage: self.dyn_needs_coverage || self.static_coverage_pages > 0,
            fixed_opaque: self.dyn_fixed_opaque && self.static_non_fixed_pages == 0,
            force_rebuild,
        })
    }

    /// Upload dirty patches/clears/motion and record the GPU Compute update & compaction passes
    /// for standard KHR TLAS build / `ALLOW_UPDATE` refit fallback.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::ray_scene) fn flush_to_gpu(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        pipelines: RayUpdatePipelines,
        static_topology_changed: bool,
        asset_blas_table: Option<(u64, BufferHandle, u32)>,
        deform_blas_table: Option<(u64, BufferHandle)>,
        cam_in_origin: glam::Vec3,
    ) -> Result<PreparedGpuTlas> {
        let (tlas_id, bindings_id, motion_len) =
            self.flush_patches_and_motion(d, rdg, frame_slot, pipelines)?;
        let dyn_topology_changed =
            self.dyn_count != self.prev_dyn_count || self.dyn_blas_hash != self.prev_dyn_blas_hash;
        self.prev_dyn_count = self.dyn_count;
        self.prev_dyn_blas_hash = self.dyn_blas_hash;

        let (clod_anchor_pos, clod_tier_shifted) =
            self.resolve_clod_anchor(asset_blas_table, cam_in_origin);

        let static_count = (self.static_high_water - RAY_DYN_RESERVED) as u32;
        let dyn_count = self.dyn_count as u32;
        let total_count = dyn_count + static_count;

        let can_refit = !static_topology_changed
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
        let compact_buf_info = {
            let cb = gpu.ensure_compact_tlas(d)?;
            (cb.device_address, cb.handle)
        };
        let upload = &gpu.uploads[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let compact_id = rdg.track_buffer(compact_buf_info.1);

        // 4. Deterministically compact `[0..dyn_count)` + `[RAY_DYN_RESERVED..static_high_water)`
        //    into `compact_tlas_buf` (`GpuOnly`), resolving indirect `.ndag` static & deformed BLAS handles!
        let compact_pc = CompactPush {
            src_tlas_bda: gpu.tlas.device_address,
            dst_tlas_bda: compact_buf_info.0,
            bindings_bda: gpu.bindings.device_address,
            asset_blas_table_bda: asset_blas_table.map_or(0, |(bda, _, _)| bda),
            deform_blas_table_bda: deform_blas_table.map_or(0, |(bda, _)| bda),
            dyn_count,
            static_base: RAY_DYN_RESERVED as u32,
            static_count,
            max_slots: MAX_RAY_INSTANCES as u32,
            motion_len,
            clod_tier_count: asset_blas_table.map_or(1, |(_, _, t)| t),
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
        if let Some((_, handle, _)) = asset_blas_table {
            compact_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        if let Some((_, handle)) = deform_blas_table {
            compact_deps.push((rdg.track_buffer(handle), RdgBufferUsage::ComputeStorageRead));
        }
        rdg.add_system(
            "RaySceneCompactPass",
            RdgQueue::AsyncCompute,
            vec![],
            compact_deps,
            GpuCommand::compute(
                pipelines.compact,
                &compact_pc,
                [total_count.max(1).div_ceil(64), 1, 1],
            ),
            false,
        );
        rdg.mark_external_buffer_output(tlas_id);
        rdg.mark_external_buffer_output(bindings_id);

        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "PersistentRayPool", "Graphics");
            frame.audit_buffer(gpu.tlas.handle, site, true)?;
            frame.audit_buffer(gpu.bindings.handle, site, true)?;
            frame.audit_buffer(compact_buf_info.1, site, true)?;
            if let Some(b) = &upload.patches {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.clears {
                frame.audit_buffer(b.handle, site, false)?;
            }
            if let Some(b) = &upload.motion {
                frame.audit_buffer(b.handle, site, false)?;
            }
        }

        Ok(PreparedGpuTlas {
            compact_tlas_bda: compact_buf_info.0,
            compact_tlas_handle: compact_buf_info.1,
            bindings_bda: gpu.bindings.device_address,
            bindings_handle: gpu.bindings.handle,
            total_count,
            needs_coverage: self.dyn_needs_coverage || self.static_coverage_pages > 0,
            fixed_opaque: self.dyn_fixed_opaque && self.static_non_fixed_pages == 0,
            can_refit,
        })
    }
}
