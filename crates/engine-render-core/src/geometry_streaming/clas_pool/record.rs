//! RDG pass recording for CLAS/Template table growth, eviction clears, and page synchronization.

use super::compact::{CompactFrame, CompactTarget, build_and_compact_jobs};
use super::{ClasClearPush, ClasClusterJob, ClasPagePool, ClasPipelines, ClasTable, PageClasEvent};
use crate::geometry_streaming::GeometryStreamingSystem;
use crate::{GpuCommand, GpuSystemGraph, RdgBufferId, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_assets::{MAX_CLUSTERS_PER_PAGE, pack_page_cluster};
use engine_rhi::BufferUsage;
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation,
    VulkanDevice, mega::BuildResources,
};
use std::sync::Arc;

/// Per-frame inputs for [`ClasPagePool::sync_pages`].
pub(crate) struct ClasSyncInput<'a> {
    pub geom: &'a mut GeometryStreamingSystem,
    pub pipes: ClasPipelines,
    pub slot_resources: &'a mut BuildResources,
    pub frame_slot: usize,
    pub cur_tl: u64,
    pub deferred: &'a DeferredDeletionQueue,
}

#[derive(Clone, Copy)]
struct InstallEntry {
    is_root: bool,
    phys_slot: u32,
    cluster_base: u32,
    cluster_count: u32,
    has_skin: bool,
}

impl ClasTable {
    fn ensure(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        needed_pages: u32,
        name: &str,
        slot_resources: &mut BuildResources,
    ) -> Result<()> {
        if needed_pages == 0 || self.pages >= needed_pages {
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
        let old_bytes = u64::from(self.pages) * u64::from(MAX_CLUSTERS_PER_PAGE) * 8;
        let next_id = rdg.track_buffer(next.handle);
        if let Some(old) = self.buf.replace(next) {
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
        self.pages = next_pages;
        Ok(())
    }
}

impl ClasPagePool {
    fn ensure_tables_for_frame(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        geom: &mut GeometryStreamingSystem,
        slot_resources: &mut BuildResources,
    ) -> Result<Vec<PageClasEvent>> {
        let root_cap = geom.root_pages_capacity();
        let stream_cap = geom.stream_pages_capacity();
        self.root_clas
            .ensure(d, rdg, root_cap, "RootClasBdaTable", slot_resources)?;
        self.stream_clas
            .ensure(d, rdg, stream_cap, "StreamClasBdaTable", slot_resources)?;
        self.cursor_rb.ensure(d, "ClasCursorRb")?;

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
            self.root_tpl
                .ensure(d, rdg, root_cap, "RootTplBdaTable", slot_resources)?;
            self.stream_tpl
                .ensure(d, rdg, stream_cap, "StreamTplBdaTable", slot_resources)?;
        }
        Ok(events)
    }

    fn partition_events_and_retire(
        &mut self,
        geom: &GeometryStreamingSystem,
        events: Vec<PageClasEvent>,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> (Vec<u32>, Vec<InstallEntry>) {
        let mut evictions = Vec::new();
        let mut installs = Vec::new();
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
                        installs.push(InstallEntry {
                            is_root,
                            phys_slot,
                            cluster_base,
                            cluster_count,
                            has_skin,
                        });
                    }
                }
            }
        }
        self.clas_arena
            .pool
            .retire_empty(retire_tl, &mut self.cursor_rb, deferred);
        self.tpl_arena
            .pool
            .retire_empty(retire_tl, &mut self.cursor_rb, deferred);
        (evictions, installs)
    }

    fn record_eviction_clears(
        &self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        evictions: &[u32],
        table_ids: [Option<RdgBufferId>; 4],
        clear_pipe: engine_rhi::PipelineHandle,
        slot_resources: &mut BuildResources,
    ) -> Result<()> {
        if evictions.is_empty() {
            return Ok(());
        }
        let mut buf = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "ClasEvictSlots",
            std::mem::size_of_val(evictions) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        buf.write_mapped(0, bytemuck::cast_slice(evictions))?;
        let slots_id = rdg.track_buffer(buf.handle);
        let slots_bda = buf.device_address;
        slot_resources.keep_buffer(buf);

        let mut deps = vec![(slots_id, RdgBufferUsage::ComputeStorageRead)];
        for id in table_ids.into_iter().flatten() {
            deps.push((id, RdgBufferUsage::ComputeStorageWrite));
        }
        let pc = ClasClearPush {
            root_clas_bda: self.root_clas_bda(),
            stream_clas_bda: self.stream_clas_bda(),
            root_tpl_bda: self.root_tpl_bda(),
            stream_tpl_bda: self.stream_tpl_bda(),
            slots_bda,
            count: evictions.len() as u32,
            _pad0: 0,
        };
        rdg.add_system(
            "ClasClearEvictedPages",
            RdgQueue::AsyncCompute,
            vec![],
            deps,
            GpuCommand::compute(clear_pipe, &pc, [evictions.len() as u32, 1, 1]),
            false,
        );
        Ok(())
    }

    /// Drain pending `PageClasEvent`s from `geom`, clear evicted page CLAS/Template entries, and
    /// build + compact Per-Page CLASes (and NV Cluster Templates for `has_skin` pages).
    pub(crate) fn sync_pages(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        input: ClasSyncInput<'_>,
    ) -> Result<()> {
        if d.mega_device().is_none() {
            return Ok(());
        }
        let ClasSyncInput {
            geom,
            pipes,
            slot_resources,
            frame_slot,
            cur_tl,
            deferred,
        } = input;
        let retire_tl = cur_tl + MAX_FRAMES_IN_FLIGHT as u64;

        self.cursor_rb.reclaim(cur_tl);
        self.clas_arena
            .pool
            .poll_completed(frame_slot, &self.cursor_rb)?;
        self.tpl_arena
            .pool
            .poll_completed(frame_slot, &self.cursor_rb)?;

        let events = self.ensure_tables_for_frame(d, rdg, geom, slot_resources)?;
        if events.is_empty() {
            return Ok(());
        }

        let (evictions, installs) =
            self.partition_events_and_retire(geom, events, retire_tl, deferred);

        let root_table_id = self.root_clas_handle().map(|h| rdg.track_buffer(h));
        let stream_table_id = self.stream_clas_handle().map(|h| rdg.track_buffer(h));
        let root_tpl_id = self.root_tpl_handle().map(|h| rdg.track_buffer(h));
        let stream_tpl_id = self.stream_tpl_handle().map(|h| rdg.track_buffer(h));

        self.record_eviction_clears(
            d,
            rdg,
            &evictions,
            [root_table_id, stream_table_id, root_tpl_id, stream_tpl_id],
            pipes.clear_pages,
            slot_resources,
        )?;

        let (clas_jobs, tpl_jobs) = collect_install_jobs(geom, &installs);
        if clas_jobs.is_empty() && tpl_jobs.is_empty() {
            return Ok(());
        }

        let bank_ids: Vec<_> = geom
            .root_bank_handles()
            .into_iter()
            .chain(geom.stream_bank_handles_live())
            .map(|h| rdg.track_buffer(h))
            .collect();

        let root_clas_bda = self.root_clas_bda();
        let stream_clas_bda = self.stream_clas_bda();
        let root_tpl_bda = self.root_tpl_bda();
        let stream_tpl_bda = self.stream_tpl_bda();

        let mut frame = CompactFrame {
            device: d,
            bank_ids: &bank_ids,
            slot_resources,
            cursor_rb: &mut self.cursor_rb,
            frame_slot,
            retire_tl,
            deferred,
        };
        build_and_compact_jobs(
            rdg,
            &mut self.clas_arena,
            CompactTarget {
                is_template: false,
                jobs: &clas_jobs,
                root_table_bda: root_clas_bda,
                stream_table_bda: stream_clas_bda,
                root_table_id,
                stream_table_id,
                prepare_pipe: pipes.prepare,
                plan_move_pipe: pipes.plan_move,
            },
            &mut frame,
        )?;
        build_and_compact_jobs(
            rdg,
            &mut self.tpl_arena,
            CompactTarget {
                is_template: true,
                jobs: &tpl_jobs,
                root_table_bda: root_tpl_bda,
                stream_table_bda: stream_tpl_bda,
                root_table_id: root_tpl_id,
                stream_table_id: stream_tpl_id,
                prepare_pipe: pipes.prepare_templates,
                plan_move_pipe: pipes.plan_move,
            },
            &mut frame,
        )
    }
}

fn collect_install_jobs(
    geom: &GeometryStreamingSystem,
    installs: &[InstallEntry],
) -> (Vec<ClasClusterJob>, Vec<ClasClusterJob>) {
    let mut clas_jobs = Vec::new();
    let mut tpl_jobs = Vec::new();
    for entry in installs {
        let page_bda = if entry.is_root {
            geom.root_page_bda(entry.phys_slot)
        } else {
            geom.stream_page_bda(entry.phys_slot)
        };
        let Some(page_bda) = page_bda else {
            continue;
        };
        let end = entry
            .cluster_base
            .saturating_add(entry.cluster_count)
            .min(MAX_CLUSTERS_PER_PAGE);
        for local_c in entry.cluster_base..end {
            let job = ClasClusterJob {
                page_bda,
                packed_cluster: pack_page_cluster(entry.is_root, entry.phys_slot, local_c),
                _pad0: 0,
            };
            clas_jobs.push(job);
            if entry.has_skin {
                tpl_jobs.push(job);
            }
        }
    }
    (clas_jobs, tpl_jobs)
}
