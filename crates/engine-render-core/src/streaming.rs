//! GPU 64 KiB Virtual Resource Page Streamer & Unified GPU Telemetry Snapshot.
//!
//! Note: Real Streaming Virtual Texture (SVT) compressed `BC7_SRGB`/`BC5_UNORM`/`BC7_UNORM`
//! physical tile pools & mip-pyramid page tables live exclusively in `VirtualTextureSystem`
//! (`virtual_texture.rs`). This module owns the shared 64 MiB `StagingRingBuffer` and
//! geometry `.pages` streaming telemetry (to be unified further in Step 4).

use anyhow::Result;
use ash::vk;
use engine_assets::{DiskIoService, PAGE_BYTES, PageReadRequest, PageTarget};
use engine_rhi_vulkan::{GpuBuffer, PageLease, StagingCopyCmd, StagingRingBuffer, VulkanDevice};
use gpu_allocator::MemoryLocation;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct VirtualStreamBudget {
    pub pool_pages: u32,
    pub max_disk_requests_per_frame: u32,
    pub max_upload_pages_per_frame: u32,
}

impl Default for VirtualStreamBudget {
    fn default() -> Self {
        Self {
            pool_pages: 512,
            max_disk_requests_per_frame: 64,
            max_upload_pages_per_frame: 48,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GpuStreamStats {
    pub pool_pages_total: u32,
    pub pages_resident: u32,
    pub pages_uploaded_this_frame: u32,
    pub total_pages_uploaded: u64,
    pub disk_reads_in_flight: u32,
    /// Real compressed BC7/BC5 Streaming Virtual Texture (SVT) telemetry from `VirtualTextureSystem`
    pub svt_tiles_resident: u32,
    pub svt_tiles_uploaded_this_frame: u32,
    pub svt_cache_hits: u64,
    pub svt_feedback_requests: u32,
    pub svt_residency_mip_bias: f32,
    /// GPU Two-Pass Hi-Z Occlusion & Virtual Shadow Map (VSM) clipmap streaming telemetry
    pub frustum_visible: u32,
    pub hiz_culled_pass1: u32,
    pub hiz_recovered_pass2: u32,
    pub vsm_pages_requested: u32,
    pub vsm_cache_hits: u32,
    pub vsm_dirty_updates: u32,
    pub vsm_pool_used: u32,
    /// Nanite-Grade Cluster DAG + 8-Way BVH + `VK_EXT_mesh_shader` + Sparse `4×4×4` Voxel Brick telemetry
    pub mesh_shader_active: bool,
    pub dag_assets_baked: u32,
    pub dag_cache_hits: u32,
    pub dag_cache_misses: u32,
    pub dag_instances_active: u32,
    pub bvh_nodes_visited: u32,
    pub dag_groups_selected: u32,
    pub tri_clusters_pass1: u32,
    pub tri_clusters_hiz_culled: u32,
    pub tri_clusters_recovered: u32,
    pub soft_tri_clusters_rendered: u32,
    pub bvh_nodes_hiz_culled: u32,
    pub gpu_scene_dirty_patches: u32,
    pub voxel_bricks_rendered: u32,
    pub soft_bricks_rendered: u32,
    pub shadow_far_bricks: u32,
    pub voxel_clusters_visible: u32,
    pub proxy_root_voxel_clusters: u32,
    pub sw_bricks_early_z_rejected: u32,
    pub sw_bricks_traced_pixels: u32,
    pub effective_cluster_tris_main: u32,
    pub effective_cluster_tris_shadow: u32,
    pub shadow_near_clusters: u32,
    pub shadow_far_clusters: u32,
    /// Decoupled Visibility Buffer + Per-Pixel Material Shading Binning telemetry
    pub vis64_deferred_material_active: bool,
    pub material_pixels_binned: u32,
    pub material_bin_pixels: [u32; 6],
    pub virtual_textures_registered: u32,
}

#[derive(Clone, Debug)]
pub struct RegisteredVirtualPackage {
    pub unit_id: u32,
    pub pages_path: PathBuf,
    pub page_count: u32,
}

pub struct GpuVirtualPageStreamer {
    pub budget: VirtualStreamBudget,
    pub page_pool: GpuBuffer,
    pub page_residency_buf: GpuBuffer,
    page_residency_cpu: Vec<u32>,
    pub staging: StagingRingBuffer,
    io: DiskIoService,
    packages: HashMap<u32, RegisteredVirtualPackage>,
    resident: HashMap<(u32, u16), PageLease>,
    page_lru: BinaryHeap<Reverse<(u64, (u32, u16))>>,
    in_flight: HashSet<(u32, u16)>,
    free_physical_pages: Vec<u32>,
    pub stats: GpuStreamStats,
}

impl GpuVirtualPageStreamer {
    pub fn new(device: Arc<VulkanDevice>, budget: VirtualStreamBudget) -> Result<Self> {
        let pool_bytes = (budget.pool_pages.max(16) as u64) * (PAGE_BYTES as u64);
        let page_pool = GpuBuffer::new(
            Arc::clone(&device),
            "GpuVirtualPagePool_64KiB",
            pool_bytes,
            vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let mut page_residency_buf = GpuBuffer::new(
            Arc::clone(&device),
            "GpuPageResidencyMask",
            1024 * 4,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let page_residency_cpu = vec![u32::MAX; 1024];
        page_residency_buf.write_mapped(0, bytemuck::cast_slice(&page_residency_cpu))?;

        let staging = StagingRingBuffer::new(device, 64 * 1024 * 1024)?;
        let io = DiskIoService::spawn()?;
        let mut free_physical_pages = Vec::with_capacity(budget.pool_pages as usize);
        for p in (0..budget.pool_pages).rev() {
            free_physical_pages.push(p);
        }
        Ok(Self {
            budget,
            page_pool,
            page_residency_buf,
            page_residency_cpu,
            staging,
            io,
            packages: HashMap::new(),
            resident: HashMap::new(),
            page_lru: BinaryHeap::new(),
            in_flight: HashSet::new(),
            free_physical_pages,
            stats: GpuStreamStats {
                pool_pages_total: budget.pool_pages,
                ..Default::default()
            },
        })
    }

    pub fn page_residency_bda(&self) -> u64 {
        self.page_residency_buf.device_address
    }

    fn set_unit_resident(&mut self, unit_id: u32, resident: bool) {
        let word_idx = ((unit_id >> 5) & 1023) as usize;
        let bit = 1u32 << (unit_id & 31);
        let prev = self.page_residency_cpu[word_idx];
        let next = if resident { prev | bit } else { prev & !bit };
        if next != prev {
            self.page_residency_cpu[word_idx] = next;
            let _ = self
                .page_residency_buf
                .write_mapped(word_idx * 4, bytemuck::bytes_of(&next));
        }
    }

    pub fn register_package(&mut self, unit_id: u32, pages_path: PathBuf) {
        if let Ok(meta) = std::fs::metadata(&pages_path) {
            let page_count = (meta.len() / PAGE_BYTES as u64) as u32;
            if page_count > 0 {
                self.packages.insert(
                    unit_id,
                    RegisteredVirtualPackage {
                        unit_id,
                        pages_path,
                        page_count,
                    },
                );
                self.set_unit_resident(unit_id, false);
            }
        }
    }

    pub fn tick(
        &mut self,
        requested_units: &[u32],
        current_timeline: u64,
        completed_timeline: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.staging.reclaim(completed_timeline);

        let mut issued = 0u32;
        for &unit_id in requested_units {
            if issued >= self.budget.max_disk_requests_per_frame {
                break;
            }
            let Some(pkg) = self.packages.get(&unit_id) else {
                continue;
            };
            let cap = pkg.page_count.min(4) as u16;
            for page_idx in 0..cap {
                let key = (unit_id, page_idx);
                if let Some(lease) = self.resident.get_mut(&key) {
                    lease.last_used_timeline = current_timeline;
                    self.page_lru.push(Reverse((current_timeline, key)));
                    continue;
                }
                if self.in_flight.contains(&key) {
                    continue;
                }
                self.in_flight.insert(key);
                self.io.submit(PageReadRequest {
                    priority: 100u16.saturating_sub(page_idx),
                    path: pkg.pages_path.clone(),
                    offset: (page_idx as u64) * (PAGE_BYTES as u64),
                    len: PAGE_BYTES,
                    expected_crc32: None,
                    target: PageTarget::GpuVirtualPage {
                        unit_id,
                        page_in_unit: page_idx,
                    },
                });
                issued += 1;
                if issued >= self.budget.max_disk_requests_per_frame {
                    break;
                }
            }
        }

        let completed = self
            .io
            .poll_completed(self.budget.max_upload_pages_per_frame as usize);
        let mut copies = Vec::new();
        for item in completed {
            let PageTarget::GpuVirtualPage {
                unit_id,
                page_in_unit,
            } = item.target
            else {
                continue;
            };
            let key = (unit_id, page_in_unit);
            self.in_flight.remove(&key);
            let Ok(bytes) = item.data else {
                continue;
            };
            let Some(phys_page) = self.alloc_or_evict_physical_page(completed_timeline) else {
                continue;
            };
            let Some(alloc) = self.staging.allocate_and_write(&bytes, 64)? else {
                self.free_physical_pages.push(phys_page);
                continue;
            };
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer: self.page_pool.handle,
                dst_offset: (phys_page as u64) * (PAGE_BYTES as u64),
                size: alloc.size,
            });
            self.resident.insert(
                key,
                PageLease {
                    physical_page: phys_page,
                    unit_id,
                    last_used_timeline: current_timeline,
                },
            );
            self.page_lru.push(Reverse((current_timeline, key)));
            if page_in_unit == 0 {
                self.set_unit_resident(unit_id, true);
            }
        }

        if !copies.is_empty() {
            self.staging.mark_submitted(current_timeline);
        }

        self.stats.pages_resident = self.resident.len() as u32;
        self.stats.pages_uploaded_this_frame = copies.len() as u32;
        self.stats.total_pages_uploaded += copies.len() as u64;
        self.stats.disk_reads_in_flight = self.in_flight.len() as u32;
        Ok(copies)
    }

    fn alloc_or_evict_physical_page(&mut self, completed_timeline: u64) -> Option<u32> {
        if let Some(p) = self.free_physical_pages.pop() {
            return Some(p);
        }
        while let Some(Reverse((stamp, key))) = self.page_lru.peek().copied() {
            match self.resident.get(&key) {
                None => {
                    self.page_lru.pop();
                }
                Some(lease) if lease.last_used_timeline != stamp => {
                    self.page_lru.pop();
                }
                Some(lease) if !lease.is_evictable(completed_timeline) => {
                    return None;
                }
                Some(_) => {
                    self.page_lru.pop();
                    let evicted = self.resident.remove(&key)?;
                    if key.1 == 0 {
                        self.set_unit_resident(key.0, false);
                    }
                    return Some(evicted.physical_page);
                }
            }
        }
        None
    }
}
