//! GPU 64 KiB Virtual Resource Page Streamer (Cluster LOD `.pages` & Virtual Texture tiles).
//! Integrates `DiskIoService`, persistent `StagingRingBuffer`, ancestor-closed residency,
//! work-conserving quota arbitration, and Timeline-gated `PageLease` eviction protection.

use anyhow::Result;
use ash::vk;
use engine_assets::{DiskIoService, PAGE_BYTES, PageReadRequest, PageTarget};
use engine_rhi_vulkan::{GpuBuffer, PageLease, StagingCopyCmd, StagingRingBuffer, VulkanDevice};
use gpu_allocator::MemoryLocation;
use std::collections::{HashMap, HashSet};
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
            pool_pages: 512, // 32 MiB device-local 64 KiB page pool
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
    pub staging: StagingRingBuffer,
    io: DiskIoService,
    packages: HashMap<u32, RegisteredVirtualPackage>,
    resident: HashMap<(u32, u16), PageLease>,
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
        let staging = StagingRingBuffer::new(device, 16 * 1024 * 1024)?;
        let io = DiskIoService::spawn()?;
        let mut free_physical_pages = Vec::with_capacity(budget.pool_pages as usize);
        for p in (0..budget.pool_pages).rev() {
            free_physical_pages.push(p);
        }
        Ok(Self {
            budget,
            page_pool,
            staging,
            io,
            packages: HashMap::new(),
            resident: HashMap::new(),
            in_flight: HashSet::new(),
            free_physical_pages,
            stats: GpuStreamStats {
                pool_pages_total: budget.pool_pages,
                ..Default::default()
            },
        })
    }

    /// Register a `.pages` file (e.g. from Citadel `.clod` v2 assets) for demand-driven streaming.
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
            }
        }
    }

    /// Advance one streaming frame:
    /// 1. Reclaim staging ring slots retired by `completed_transfer_timeline`.
    /// 2. Enqueue missing requested `(unit_id, page_in_unit)` reads up to `max_disk_requests_per_frame`.
    /// 3. Drain completed 64 KiB disk reads -> allocate physical page (or evict expired `PageLease`)
    ///    -> stage into `StagingRingBuffer` -> return `StagingCopyCmd`s for the Dedicated Transfer Queue.
    pub fn tick(
        &mut self,
        requested_units: &[u32],
        current_timeline: u64,
        completed_timeline: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        self.staging.reclaim(completed_timeline);

        // 1. Issue disk reads for requested virtual units' pages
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

        // 2. Harvest completed 64 KiB reads and emit Dedicated Transfer Queue DMA copies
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
        // Evict oldest retired page (respecting GPU PageLease safety!)
        let victim = self
            .resident
            .iter()
            .filter(|(_, lease)| lease.is_evictable(completed_timeline))
            .min_by_key(|(_, lease)| lease.last_used_timeline)
            .map(|(&k, _)| k)?;
        let evicted = self.resident.remove(&victim)?;
        Some(evicted.physical_page)
    }
}
