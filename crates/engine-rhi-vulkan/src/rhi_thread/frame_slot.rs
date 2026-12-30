//! Submission resources that can be reused together only once all three queues retire.

use crate::batch_pool::BatchPool;
use crate::device::VulkanDevice;
use crate::profiler::{GpuProfiler, TimestampSlot};
use anyhow::{Context, Result};
use ash::vk;
use std::sync::Arc;

#[derive(Clone, Copy, Default)]
pub(super) struct FrameTimelines {
    pub graphics: u64,
    pub compute: u64,
    pub transfer: u64,
}

impl FrameTimelines {
    pub fn wait(self, device: &VulkanDevice) -> Result<()> {
        if self.graphics == 0 {
            // The final graphics batch always signals for a submitted frame.
            debug_assert_eq!((self.compute, self.transfer), (0, 0));
            return Ok(());
        }
        if self.compute == 0
            && self.transfer == 0
            && device.completed_graphics_timeline()? >= self.graphics
        {
            return Ok(());
        }
        let semaphores = [
            device.graphics_timeline,
            device.compute_timeline,
            device.transfer_timeline,
        ];
        let values = [self.graphics, self.compute, self.transfer];
        // A zero target is already satisfied. One wait-all avoids separate host
        // calls for graphics, async compute and transfer on every slot reuse.
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        unsafe { device.device.wait_semaphores(&info, u64::MAX) }
            .context("wait Vulkan frame timelines")
    }
}

pub(super) struct FrameSlot {
    device: Arc<VulkanDevice>,
    pub graphics: BatchPool,
    pub compute: Option<BatchPool>,
    pub transfer: BatchPool,
    pub profile: TimestampSlot,
    pub image_available: vk::Semaphore,
    pub timelines: FrameTimelines,
}

impl FrameSlot {
    pub fn new(device: &Arc<VulkanDevice>, output: &GpuProfiler) -> Result<Self> {
        let compute = if device.queues.has_dedicated_compute {
            Some(BatchPool::new(device.clone(), device.queues.compute)?)
        } else {
            None
        };
        Ok(Self {
            device: device.clone(),
            graphics: BatchPool::new(device.clone(), device.queues.graphics)?,
            compute,
            transfer: BatchPool::new(device.clone(), device.queues.transfer)?,
            profile: TimestampSlot::new(device.clone(), output.clone()),
            image_available: unsafe {
                device
                    .device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            }?,
            timelines: FrameTimelines::default(),
        })
    }
}

impl Drop for FrameSlot {
    fn drop(&mut self) {
        unsafe {
            self.device
                .device
                .destroy_semaphore(self.image_available, None)
        };
    }
}
