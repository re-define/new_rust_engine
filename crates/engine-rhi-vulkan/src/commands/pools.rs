//! Per-worker, per-frame-in-flight Vulkan secondary command buffer pools.

use crate::convert::from_vk_cmd;
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk;
use engine_rhi::CommandBufferHandle;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct WorkerFramePool {
    pool: vk::CommandPool,
    preallocated: Vec<vk::CommandBuffer>,
    overflow: Mutex<Vec<vk::CommandBuffer>>,
    cursor: AtomicUsize,
}

/// Worker `w` exclusively records into `pools[w][frame_slot]`.
/// The preallocated path needs no locks, overflow storage is cached across frames.
pub struct WorkerCommandPools {
    device: Arc<VulkanDevice>,
    pools: Vec<[WorkerFramePool; MAX_FRAMES_IN_FLIGHT]>,
}

impl WorkerCommandPools {
    pub fn new(device: Arc<VulkanDevice>, worker_slots: usize, queue_family: u32) -> Result<Self> {
        ensure!(
            worker_slots > 0,
            "command pools require at least one worker"
        );
        let mut owner = Self {
            device,
            pools: Vec::new(),
        };
        owner
            .pools
            .try_reserve_exact(worker_slots)
            .with_context(|| format!("reserve command pools for {worker_slots} workers"))?;
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        for worker in 0..worker_slots {
            // Drop owns every successful pool before the next fallible operation.
            owner.pools.push(Default::default());
            for (slot, frame) in owner.pools[worker].iter_mut().enumerate() {
                frame.pool = unsafe { owner.device.device.create_command_pool(&info, None) }
                    .with_context(|| {
                        format!("create command pool for worker {worker}, slot {slot}")
                    })?;
                let allocation = vk::CommandBufferAllocateInfo::default()
                    .command_pool(frame.pool)
                    .level(vk::CommandBufferLevel::SECONDARY)
                    .command_buffer_count(8);
                frame.preallocated =
                    unsafe { owner.device.device.allocate_command_buffers(&allocation) }
                        .with_context(|| {
                            format!(
                                "preallocate secondary buffers for worker {worker}, slot {slot}"
                            )
                        })?;
            }
        }
        Ok(owner)
    }

    /// Reset a retired slot before its workers start recording. Keep the cursor
    /// dirty on a failed reset so retrying cannot silently reuse those commands.
    pub fn reset_frame_slot(&self, frame_slot: usize) -> Result<()> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        for worker in &self.pools {
            let frame = &worker[slot];
            if frame.cursor.load(Ordering::Relaxed) > 0 {
                unsafe {
                    self.device
                        .device
                        .reset_command_pool(frame.pool, vk::CommandPoolResetFlags::empty())?;
                }
                frame.cursor.store(0, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Checkout a secondary command buffer belonging exclusively to `worker_index`.
    pub fn acquire_secondary(
        &self,
        worker_index: usize,
        frame_slot: usize,
    ) -> Result<CommandBufferHandle> {
        let worker = self
            .pools
            .get(worker_index)
            .with_context(|| format!("invalid command pool worker {worker_index}"))?;
        let frame = &worker[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let idx = frame.cursor.fetch_add(1, Ordering::Relaxed);
        if let Some(&cmd) = frame.preallocated.get(idx) {
            return Ok(from_vk_cmd(cmd));
        }
        let overflow_index = idx - frame.preallocated.len();
        let mut overflow = frame.overflow.lock().unwrap();
        while overflow.len() <= overflow_index {
            let allocation = vk::CommandBufferAllocateInfo::default()
                .command_pool(frame.pool)
                .level(vk::CommandBufferLevel::SECONDARY)
                .command_buffer_count(4);
            let batch = unsafe { self.device.device.allocate_command_buffers(&allocation) }
                .with_context(|| {
                    format!("grow secondary buffers for worker {worker_index}, slot {frame_slot}")
                })?;
            overflow.extend(batch);
        }
        Ok(from_vk_cmd(overflow[overflow_index]))
    }
}

impl Drop for WorkerCommandPools {
    fn drop(&mut self) {
        for frame in self.pools.iter().flatten() {
            if frame.pool != vk::CommandPool::null() {
                unsafe { self.device.device.destroy_command_pool(frame.pool, None) };
            }
        }
    }
}
