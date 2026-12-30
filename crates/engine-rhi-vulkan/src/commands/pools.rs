//! Lock-free per-worker, per-frame-in-flight Vulkan secondary command buffer pools.

use crate::convert::from_vk_cmd;
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use anyhow::Result;
use ash::vk;
use engine_rhi::CommandBufferHandle;
use std::sync::{Arc, Mutex};

/// Per-Worker × Per-Frame-in-Flight lock-free Vulkan CommandPool matrix.
/// Worker `w` exclusively owns `pools[w][frame_slot]` during frame recording,
/// allowing parallel Secondary Command Buffer recording with zero contention.
pub struct WorkerCommandPools {
    device: Arc<VulkanDevice>,
    pools: Vec<[vk::CommandPool; MAX_FRAMES_IN_FLIGHT]>,
    secondary_buffers: Vec<[Vec<vk::CommandBuffer>; MAX_FRAMES_IN_FLIGHT]>,
    overflow_buffers: Vec<[Mutex<Vec<vk::CommandBuffer>>; MAX_FRAMES_IN_FLIGHT]>,
    cursors: Vec<[std::sync::atomic::AtomicUsize; MAX_FRAMES_IN_FLIGHT]>,
}

impl WorkerCommandPools {
    pub fn new(device: Arc<VulkanDevice>, worker_slots: usize, queue_family: u32) -> Result<Self> {
        anyhow::ensure!(
            worker_slots > 0,
            "command pools require at least one worker"
        );
        let mut pools = Vec::with_capacity(worker_slots);
        let mut secondary_buffers = Vec::with_capacity(worker_slots);
        let mut overflow_buffers = Vec::with_capacity(worker_slots);
        let mut cursors = Vec::with_capacity(worker_slots);

        for _ in 0..worker_slots {
            let mut per_frame_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
            let mut per_frame_bufs: [Vec<vk::CommandBuffer>; MAX_FRAMES_IN_FLIGHT] =
                std::array::from_fn(|_| Vec::new());
            for slot in 0..MAX_FRAMES_IN_FLIGHT {
                let info = vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT);
                let pool = unsafe { device.device.create_command_pool(&info, None) }?;
                per_frame_pools[slot] = pool;
                // Pre-allocate 8 secondary command buffers per worker per frame slot
                let alloc_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::SECONDARY)
                    .command_buffer_count(8);
                per_frame_bufs[slot] =
                    unsafe { device.device.allocate_command_buffers(&alloc_info) }?;
            }
            pools.push(per_frame_pools);
            secondary_buffers.push(per_frame_bufs);
            overflow_buffers.push(std::array::from_fn(|_| Mutex::new(Vec::new())));
            cursors.push(std::array::from_fn(|_| {
                std::sync::atomic::AtomicUsize::new(0)
            }));
        }

        Ok(Self {
            device,
            pools,
            secondary_buffers,
            overflow_buffers,
            cursors,
        })
    }

    /// Reset only worker pools that actually recorded commands during `frame_slot`.
    pub fn reset_frame_slot(&self, frame_slot: usize) -> Result<()> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        for w in 0..self.pools.len() {
            if self.cursors[w][slot].swap(0, std::sync::atomic::Ordering::Relaxed) > 0 {
                unsafe {
                    self.device.device.reset_command_pool(
                        self.pools[w][slot],
                        vk::CommandPoolResetFlags::empty(),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Checkout a Secondary Command Buffer belonging exclusively to `worker_index`,
    /// caching any dynamically allocated overflow buffers for reuse on subsequent frames.
    pub fn acquire_secondary(
        &self,
        worker_index: usize,
        frame_slot: usize,
    ) -> Result<CommandBufferHandle> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        anyhow::ensure!(
            worker_index < self.pools.len(),
            "invalid command pool worker {worker_index}"
        );
        let w = worker_index;
        let idx = self.cursors[w][slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let prealloc_len = self.secondary_buffers[w][slot].len();
        if idx < prealloc_len {
            Ok(from_vk_cmd(self.secondary_buffers[w][slot][idx]))
        } else {
            let ov_idx = idx - prealloc_len;
            let mut ov = self.overflow_buffers[w][slot].lock().unwrap();
            while ov.len() <= ov_idx {
                let alloc_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pools[w][slot])
                    .level(vk::CommandBufferLevel::SECONDARY)
                    .command_buffer_count(4);
                let batch = unsafe { self.device.device.allocate_command_buffers(&alloc_info) }?;
                ov.extend(batch);
            }
            Ok(from_vk_cmd(ov[ov_idx]))
        }
    }
}

impl Drop for WorkerCommandPools {
    fn drop(&mut self) {
        for per_frame in &self.pools {
            for &pool in per_frame {
                if pool != vk::CommandPool::null() {
                    unsafe { self.device.device.destroy_command_pool(pool, None) };
                }
            }
        }
    }
}
