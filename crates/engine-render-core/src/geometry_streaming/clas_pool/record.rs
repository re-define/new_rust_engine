//! RDG pass recording for CLAS/Template table growth, eviction clears, implicit builds, and compaction.

use super::arena::{CompactArena, ScratchBuffers};
use super::{
    CLAS_FIRST_SLAB_BYTES, CLAS_SLAB_BYTES, ClasClearPush, ClasClusterJob, ClasPagePool,
    ClasPipelines, ClasPlanMovePush, ClasPreparePush, MAX_CLAS_BATCH, MAX_IDX_BYTES_PER_CLUSTER,
    MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32, MAX_TPL_BATCH, PageClasEvent,
    TPL_FIRST_SLAB_BYTES, TPL_SLAB_BYTES,
};
use crate::geometry_streaming::GeometryStreamingSystem;
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::{Context, Result};
use engine_assets::{MAX_CLUSTERS_PER_PAGE, pack_page_cluster};
use engine_rhi::{BufferUsage, PipelineHandle};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice,
    mega::{
        AccelerationBuild, BuildResources, ClusterBuildLimits, ClusterOp, ClusterOpMode,
        ClusterType, MoveObjectsInfo, NvIndirectBuild, Template, TriangleClusterInfo,
    },
};
use std::sync::Arc;

impl ClasPagePool {
    #[allow(clippy::too_many_arguments)]
    fn ensure_table(
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        buf: &mut Option<GpuBuffer>,
        cur_pages: &mut u32,
        needed_pages: u32,
        name: &str,
        slot_resources: &mut BuildResources,
    ) -> Result<()> {
        if needed_pages == 0 || *cur_pages >= needed_pages {
            return Ok(());
        }
        let next_pages = needed_pages.max(512).next_power_of_two();
        let bytes = u64::from(next_pages) * u64::from(MAX_CLUSTERS_PER_PAGE) * 8;
        let next = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            name,
            bytes,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::TRANSFER_DST
                | BufferUsage::TRANSFER_SRC
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::GpuOnly,
        )?;
        let old_bytes = u64::from(*cur_pages) * u64::from(MAX_CLUSTERS_PER_PAGE) * 8;
        let next_id = rdg.track_buffer(next.handle);
        if let Some(old) = buf.replace(next) {
            if old_bytes > 0 {
                let old_id = rdg.track_buffer(old.handle);
                rdg.add_system(
                    "ClasGrowTableCopy",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![
                        (old_id, RdgBufferUsage::TransferSrc),
                        (next_id, RdgBufferUsage::TransferDst),
                    ],
                    GpuCommand::CopyBuffer {
                        src: old_id,
                        src_offset: 0,
                        dst: next_id,
                        dst_offset: 0,
                        size: old_bytes,
                    },
                    true,
                );
            }
            slot_resources.keep_buffer(old);
        }
        if bytes > old_bytes {
            rdg.fill_buffer_range(
                "ClasGrowTableZero",
                RdgQueue::AsyncCompute,
                next_id,
                old_bytes,
                bytes - old_bytes,
                0,
            );
        }
        *cur_pages = next_pages;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_and_compact_jobs(
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        arena: &mut CompactArena,
        is_template: bool,
        all_jobs: &[ClasClusterJob],
        bank_ids: &[crate::RdgBufferId],
        root_table_bda: u64,
        stream_table_bda: u64,
        root_table_id: Option<crate::RdgBufferId>,
        stream_table_id: Option<crate::RdgBufferId>,
        prepare_pipe: PipelineHandle,
        plan_move_pipe: PipelineHandle,
        slot_resources: &mut BuildResources,
        frame_slot: usize,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<()> {
        if all_jobs.is_empty() {
            return Ok(());
        }
        let ext = d.mega_device().context("NV CLAS unavailable")?;
        let (max_batch, op, ctype, info_stride, align, first_b, next_b, tag) = if is_template {
            (
                MAX_TPL_BATCH,
                ClusterOp::BuildTriangleClusterTemplate,
                ClusterType::TriangleClusterTemplate,
                size_of::<Template>(),
                ext.template_alignment,
                TPL_FIRST_SLAB_BYTES,
                TPL_SLAB_BYTES,
                "TplArena",
            )
        } else {
            (
                MAX_CLAS_BATCH,
                ClusterOp::BuildTriangleCluster,
                ClusterType::TriangleCluster,
                size_of::<TriangleClusterInfo>(),
                ext.cluster_alignment,
                CLAS_FIRST_SLAB_BYTES,
                CLAS_SLAB_BYTES,
                "ClasArena",
            )
        };

        let batch_cap = all_jobs.len().min(max_batch);
        if arena
            .scratch
            .as_ref()
            .is_none_or(|s| s.capacity < batch_cap)
            && let Some(old) = arena.scratch.replace(ScratchBuffers::new(
                d,
                batch_cap.next_power_of_two().min(max_batch),
                is_template,
            )?)
        {
            deferred.push(retire_tl, old);
        }

        let mut jobs_buf = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            if is_template {
                "TplClusterJobs"
            } else {
                "ClasClusterJobs"
            },
            std::mem::size_of_val(all_jobs) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        jobs_buf.write_mapped(0, bytemuck::cast_slice(all_jobs))?;
        let jobs_id = rdg.track_buffer(jobs_buf.handle);
        let jobs_base_bda = jobs_buf.device_address;
        slot_resources.keep_buffer(jobs_buf);

        let mut offset = 0usize;
        while offset < all_jobs.len() {
            let chunk_len = (all_jobs.len() - offset).min(max_batch);
            let build_limits = ClusterBuildLimits::triangle_clusters(
                op,
                ClusterOpMode::ImplicitDestinations,
                chunk_len as u32,
                [MAX_MESHLET_TRIS_U32, MAX_MESHLET_VERTS_U32],
                [
                    chunk_len as u32 * MAX_MESHLET_TRIS_U32,
                    chunk_len as u32 * MAX_MESHLET_VERTS_U32,
                ],
                false,
            );
            let build_sizes = build_limits.build_sizes(d);
            let upper_blocks = build_sizes.acceleration_structure_size.div_ceil(align) as u32;
            let slab_idx = arena.ensure_slab(d, align, upper_blocks, first_b, next_b, tag)?;
            let slab_id = arena.slabs[slab_idx].id;
            arena.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT] =
                arena.slabs[slab_idx].in_flight_upper_blocks[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .saturating_add(upper_blocks);

            let mut last_owner: Option<(bool, u32)> = None;
            for job in &all_jobs[offset..offset + chunk_len] {
                let is_root = (job.packed_cluster & engine_assets::PHYS_PAGE_ROOT_BIT) != 0;
                let phys_slot = (job.packed_cluster & !engine_assets::PHYS_PAGE_ROOT_BIT)
                    >> engine_assets::CLUSTER_INDEX_BITS;
                let owner = (is_root, phys_slot);
                if last_owner == Some(owner) {
                    continue;
                }
                last_owner = Some(owner);
                let list = arena.slot_slabs.entry(owner).or_default();
                if !list.contains(&slab_id) {
                    list.push(slab_id);
                    arena.slabs[slab_idx].live_refs += 1;
                }
            }

            let sc = arena.scratch.as_ref().unwrap();
            let slab = &mut arena.slabs[slab_idx];

            let counters_id = rdg.track_buffer(sc.counters.handle);
            let infos_id = rdg.track_buffer(sc.infos.handle);
            let target_slots_id = rdg.track_buffer(sc.target_slots.handle);
            let scratch_idx_id = rdg.track_buffer(sc.scratch_indices.handle);
            let tmp_addrs_id = rdg.track_buffer(sc.tmp_addrs.handle);
            let tmp_sizes_id = rdg.track_buffer(sc.tmp_sizes.handle);
            let move_srcs_id = rdg.track_buffer(sc.move_srcs.handle);
            let move_dsts_id = rdg.track_buffer(sc.move_dsts.handle);
            let implicit_id = rdg.track_buffer(sc.implicit_tmp.handle);
            let scratch_id = rdg.track_buffer(sc.build_scratch.handle);
            let slab_buf_id = rdg.track_buffer(slab.storage.handle);
            let cursor_id = rdg.track_buffer(slab.cursor_gpu.handle);
            let rb_id =
                rdg.track_buffer(slab.cursor_readback[frame_slot % MAX_FRAMES_IN_FLIGHT].handle);
            if slab.needs_init {
                rdg.fill_buffer_range(
                    if is_template {
                        "TplInitSlabCursor"
                    } else {
                        "ClasInitSlabCursor"
                    },
                    RdgQueue::AsyncCompute,
                    cursor_id,
                    0,
                    16,
                    0,
                );
                slab.needs_init = false;
            }

            rdg.fill_buffer_range(
                if is_template {
                    "TplResetCounters"
                } else {
                    "ClasResetCounters"
                },
                RdgQueue::AsyncCompute,
                counters_id,
                0,
                8,
                0,
            );

            let mut prep_deps = Vec::with_capacity(bank_ids.len() + 5);
            for &bid in bank_ids {
                prep_deps.push((bid, RdgBufferUsage::ComputeStorageRead));
            }
            prep_deps.push((jobs_id, RdgBufferUsage::ComputeStorageRead));
            prep_deps.push((infos_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((target_slots_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((scratch_idx_id, RdgBufferUsage::ComputeStorageWrite));
            prep_deps.push((counters_id, RdgBufferUsage::ComputeStorageReadWrite));

            let prep_pc = ClasPreparePush {
                jobs_bda: jobs_base_bda + (offset * size_of::<ClasClusterJob>()) as u64,
                tri_infos_bda: sc.infos.device_address,
                target_slots_bda: sc.target_slots.device_address,
                scratch_idx_bda: sc.scratch_indices.device_address,
                counters_bda: sc.counters.device_address,
                job_count: chunk_len as u32,
                max_scratch_idx_bytes: (sc.capacity as u64 * MAX_IDX_BYTES_PER_CLUSTER) as u32,
            };
            rdg.add_system(
                if is_template {
                    "TplPagePrepare"
                } else {
                    "ClasPagePrepare"
                },
                RdgQueue::AsyncCompute,
                vec![],
                prep_deps,
                GpuCommand::compute(prepare_pipe, &prep_pc, [chunk_len as u32, 1, 1]),
                false,
            );

            let mut build_deps = Vec::with_capacity(bank_ids.len() + 7);
            for &bid in bank_ids {
                build_deps.push((bid, RdgBufferUsage::AccelerationInput));
            }
            build_deps.push((infos_id, RdgBufferUsage::AccelerationIndirectInput));
            build_deps.push((scratch_idx_id, RdgBufferUsage::AccelerationInput));
            build_deps.push((counters_id, RdgBufferUsage::AccelerationIndirectInput));
            build_deps.push((implicit_id, RdgBufferUsage::AccelerationOutput));
            build_deps.push((scratch_id, RdgBufferUsage::AccelerationScratch));
            build_deps.push((tmp_addrs_id, RdgBufferUsage::AccelerationOutput));
            build_deps.push((tmp_sizes_id, RdgBufferUsage::AccelerationOutput));

            let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
                limits: build_limits,
                implicit: sc.implicit_tmp.device_address.next_multiple_of(align),
                implicit_bytes: sc.implicit_bytes,
                scratch: sc
                    .build_scratch
                    .device_address
                    .next_multiple_of(ext.scratch_alignment),
                scratch_bytes: sc.build_scratch_bytes,
                dst_addresses: sc.tmp_addrs.device_address,
                dst_addresses_stride: 8,
                dst_addresses_bytes: (chunk_len * 8) as u64,
                dst_sizes: sc.tmp_sizes.device_address,
                dst_sizes_stride: 4,
                dst_sizes_bytes: (chunk_len * 4) as u64,
                src_infos: sc.infos.device_address,
                src_infos_stride: info_stride as u64,
                src_infos_bytes: (chunk_len * info_stride) as u64,
                count_address: sc.counters.device_address,
                resolution_flags: 0,
            });
            rdg.add_system(
                if is_template {
                    "TplPageBuildImplicit"
                } else {
                    "ClasPageBuildImplicit"
                },
                RdgQueue::AsyncCompute,
                vec![],
                build_deps,
                GpuCommand::acceleration(build_cmd),
                true,
            );

            let mut plan_deps = vec![
                (counters_id, RdgBufferUsage::ComputeStorageReadWrite),
                (tmp_addrs_id, RdgBufferUsage::ComputeStorageRead),
                (tmp_sizes_id, RdgBufferUsage::ComputeStorageRead),
                (target_slots_id, RdgBufferUsage::ComputeStorageRead),
                (move_srcs_id, RdgBufferUsage::ComputeStorageWrite),
                (move_dsts_id, RdgBufferUsage::ComputeStorageWrite),
                (cursor_id, RdgBufferUsage::ComputeStorageReadWrite),
                (rb_id, RdgBufferUsage::ComputeStorageWrite),
            ];
            if let Some(id) = root_table_id {
                plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            if let Some(id) = stream_table_id {
                plan_deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            let plan_pc = ClasPlanMovePush {
                counters_bda: sc.counters.device_address,
                tmp_addrs_bda: sc.tmp_addrs.device_address,
                tmp_sizes_bda: sc.tmp_sizes.device_address,
                target_slots_bda: sc.target_slots.device_address,
                move_srcs_bda: sc.move_srcs.device_address,
                move_dsts_bda: sc.move_dsts.device_address,
                root_clas_bda: root_table_bda,
                stream_clas_bda: stream_table_bda,
                slab_cursor_bda: slab.cursor_gpu.device_address,
                readback_cursor_bda: slab.cursor_readback[frame_slot % MAX_FRAMES_IN_FLIGHT]
                    .device_address,
                slab_base_bda: slab.base_bda,
                slab_capacity_blocks: slab.capacity_blocks,
                align_bytes: align as u32,
            };
            rdg.add_system(
                if is_template {
                    "TplPagePlanMove"
                } else {
                    "ClasPagePlanMove"
                },
                RdgQueue::AsyncCompute,
                vec![],
                plan_deps,
                GpuCommand::compute(plan_move_pipe, &plan_pc, [1, 1, 1]),
                false,
            );

            let move_limits = ClusterBuildLimits::move_objects(
                ctype,
                chunk_len as u32,
                build_sizes.acceleration_structure_size,
                true,
            );
            let move_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
                limits: move_limits,
                implicit: 0,
                implicit_bytes: 0,
                scratch: sc
                    .build_scratch
                    .device_address
                    .next_multiple_of(ext.scratch_alignment),
                scratch_bytes: sc.build_scratch_bytes,
                dst_addresses: sc.move_dsts.device_address,
                dst_addresses_stride: 8,
                dst_addresses_bytes: (chunk_len * 8) as u64,
                dst_sizes: 0,
                dst_sizes_stride: 0,
                dst_sizes_bytes: 0,
                src_infos: sc.move_srcs.device_address,
                src_infos_stride: size_of::<MoveObjectsInfo>() as u64,
                src_infos_bytes: (chunk_len * size_of::<MoveObjectsInfo>()) as u64,
                count_address: sc.counters.device_address,
                resolution_flags: 0,
            });
            rdg.add_system(
                if is_template {
                    "TplPageMoveCompact"
                } else {
                    "ClasPageMoveCompact"
                },
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (counters_id, RdgBufferUsage::AccelerationIndirectInput),
                    (move_srcs_id, RdgBufferUsage::AccelerationIndirectInput),
                    (move_dsts_id, RdgBufferUsage::AccelerationInput),
                    (implicit_id, RdgBufferUsage::AccelerationInput),
                    (scratch_id, RdgBufferUsage::AccelerationScratch),
                    (slab_buf_id, RdgBufferUsage::AccelerationOutput),
                ],
                GpuCommand::acceleration(move_cmd),
                true,
            );

            offset += chunk_len;
        }
        Ok(())
    }

    /// Drain pending `PageClasEvent`s from `geom`, clear evicted page CLAS/Template entries, and
    /// build + compact Per-Page CLASes (and NV Cluster Templates for `has_skin` pages).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_pages(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom: &mut GeometryStreamingSystem,
        pipes: ClasPipelines,
        slot_resources: &mut BuildResources,
        frame_slot: usize,
        cur_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<()> {
        if d.mega_device().is_none() {
            return Ok(());
        }
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;

        self.clas_arena.poll_completed(frame_slot);
        self.tpl_arena.poll_completed(frame_slot);

        Self::ensure_table(
            d,
            rdg,
            &mut self.root_clas_table,
            &mut self.root_table_pages,
            geom.root_pages_capacity(),
            "RootClasBdaTable",
            slot_resources,
        )?;
        Self::ensure_table(
            d,
            rdg,
            &mut self.stream_clas_table,
            &mut self.stream_table_pages,
            geom.stream_pages_capacity(),
            "StreamClasBdaTable",
            slot_resources,
        )?;

        let events = geom.drain_clas_events();
        let any_new_skin = events.iter().any(|e| {
            matches!(
                e,
                PageClasEvent::Installed {
                    has_skin: true,
                    cluster_count,
                    ..
                } if *cluster_count > 0
            )
        });
        if any_new_skin {
            self.has_any_skin_pages = true;
        }
        if self.has_any_skin_pages {
            Self::ensure_table(
                d,
                rdg,
                &mut self.root_tpl_table,
                &mut self.root_tpl_pages,
                geom.root_pages_capacity(),
                "RootTplBdaTable",
                slot_resources,
            )?;
            Self::ensure_table(
                d,
                rdg,
                &mut self.stream_tpl_table,
                &mut self.stream_tpl_pages,
                geom.stream_pages_capacity(),
                "StreamTplBdaTable",
                slot_resources,
            )?;
        }

        if events.is_empty() {
            return Ok(());
        }

        let mut evictions: Vec<u32> = Vec::new();
        let mut installs: Vec<(bool, u32, u32, u32, bool)> = Vec::new();
        for ev in events {
            match ev {
                PageClasEvent::Evicted { is_root, phys_slot } => {
                    evictions.push(
                        (if is_root {
                            engine_assets::PHYS_PAGE_ROOT_BIT
                        } else {
                            0
                        }) | phys_slot,
                    );
                    self.clas_arena.on_evict((is_root, phys_slot));
                    self.tpl_arena.on_evict((is_root, phys_slot));
                }
                PageClasEvent::Installed {
                    is_root,
                    phys_slot,
                    cluster_base,
                    cluster_count,
                    has_skin,
                } => {
                    if cluster_count > 0 && geom.is_page_resident(is_root, phys_slot) {
                        installs.push((is_root, phys_slot, cluster_base, cluster_count, has_skin));
                    }
                }
            }
        }
        self.clas_arena.retire_empty(retire_tl, deferred);
        self.tpl_arena.retire_empty(retire_tl, deferred);

        let root_clas_bda = self.root_clas_bda();
        let stream_clas_bda = self.stream_clas_bda();
        let root_tpl_bda = self.root_tpl_bda();
        let stream_tpl_bda = self.stream_tpl_bda();
        let root_table_id = self.root_clas_handle().map(|h| rdg.track_buffer(h));
        let stream_table_id = self.stream_clas_handle().map(|h| rdg.track_buffer(h));
        let root_tpl_id = self.root_tpl_handle().map(|h| rdg.track_buffer(h));
        let stream_tpl_id = self.stream_tpl_handle().map(|h| rdg.track_buffer(h));

        if !evictions.is_empty() {
            let mut buf = GpuBuffer::new(
                Arc::clone(d),
                MemoryClass::RayTracing,
                "ClasEvictSlots",
                (evictions.len() * 4) as u64,
                BufferUsage::STORAGE_BUFFER,
                MemoryLocation::CpuToGpu,
            )?;
            buf.write_mapped(0, bytemuck::cast_slice(&evictions))?;
            let slots_id = rdg.track_buffer(buf.handle);
            let slots_bda = buf.device_address;
            slot_resources.keep_buffer(buf);

            let mut deps = vec![(slots_id, RdgBufferUsage::ComputeStorageRead)];
            for id in [root_table_id, stream_table_id, root_tpl_id, stream_tpl_id]
                .into_iter()
                .flatten()
            {
                deps.push((id, RdgBufferUsage::ComputeStorageWrite));
            }
            let pc = ClasClearPush {
                root_clas_bda,
                stream_clas_bda,
                root_tpl_bda,
                stream_tpl_bda,
                slots_bda,
                count: evictions.len() as u32,
                _pad0: 0,
            };
            rdg.add_system(
                "ClasClearEvictedPages",
                RdgQueue::AsyncCompute,
                vec![],
                deps,
                GpuCommand::compute(pipes.clear_pages, &pc, [evictions.len() as u32, 1, 1]),
                false,
            );
        }

        let mut clas_jobs: Vec<ClasClusterJob> = Vec::new();
        let mut tpl_jobs: Vec<ClasClusterJob> = Vec::new();

        for (is_root, phys_slot, cluster_base, cluster_count, has_skin) in installs {
            let page_bda = if is_root {
                geom.root_page_bda(phys_slot)
            } else {
                geom.stream_page_bda(phys_slot)
            };
            let Some(page_bda) = page_bda else {
                continue;
            };
            let end = cluster_base
                .saturating_add(cluster_count)
                .min(MAX_CLUSTERS_PER_PAGE);
            for local_c in cluster_base..end {
                let job = ClasClusterJob {
                    page_bda,
                    packed_cluster: pack_page_cluster(is_root, phys_slot, local_c),
                    _pad0: 0,
                };
                clas_jobs.push(job);
                if has_skin {
                    tpl_jobs.push(job);
                }
            }
        }

        if clas_jobs.is_empty() && tpl_jobs.is_empty() {
            return Ok(());
        }

        let bank_ids: Vec<_> = geom
            .root_bank_handles()
            .into_iter()
            .chain(geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();

        Self::build_and_compact_jobs(
            d,
            rdg,
            &mut self.clas_arena,
            false,
            &clas_jobs,
            &bank_ids,
            root_clas_bda,
            stream_clas_bda,
            root_table_id,
            stream_table_id,
            pipes.prepare,
            pipes.plan_move,
            slot_resources,
            frame_slot,
            retire_tl,
            deferred,
        )?;
        Self::build_and_compact_jobs(
            d,
            rdg,
            &mut self.tpl_arena,
            true,
            &tpl_jobs,
            &bank_ids,
            root_tpl_bda,
            stream_tpl_bda,
            root_tpl_id,
            stream_tpl_id,
            pipes.prepare_templates,
            pipes.plan_move,
            slot_resources,
            frame_slot,
            retire_tl,
            deferred,
        )?;
        Ok(())
    }
}
