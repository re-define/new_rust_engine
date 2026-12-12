use crate::VulkanDevice;
use anyhow::Result;
use ash::vk;
use std::sync::Arc;

/// One queue family and frame slot. Resources grow to the high-water mark.
/// Call reset only after the previous submissions for this slot have retired.
pub(crate) struct BatchPool {
    device: Arc<VulkanDevice>,
    pool: vk::CommandPool,
    batches: Vec<(vk::CommandBuffer, Vec<vk::Event>)>,
    cursor: usize,
}

impl BatchPool {
    pub fn new(device: Arc<VulkanDevice>, family: u32) -> Result<Self> {
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let pool = unsafe { device.device.create_command_pool(&info, None) }?;
        Ok(Self {
            device,
            pool,
            batches: Vec::new(),
            cursor: 0,
        })
    }

    pub fn reset(&mut self) -> Result<()> {
        unsafe {
            self.device
                .device
                .reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())
        }?;
        self.cursor = 0;
        Ok(())
    }

    pub fn next(&mut self, event_count: u32) -> Result<(vk::CommandBuffer, &[vk::Event])> {
        if self.cursor == self.batches.len() {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let cmd = unsafe { self.device.device.allocate_command_buffers(&info) }?[0];
            self.batches.push((cmd, Vec::new()));
        }
        let (cmd, events) = &mut self.batches[self.cursor];
        let count = event_count as usize;
        while events.len() < count {
            let info = vk::EventCreateInfo::default().flags(vk::EventCreateFlags::DEVICE_ONLY);
            events.push(unsafe { self.device.device.create_event(&info, None) }?);
        }
        self.cursor += 1;
        Ok((*cmd, &events[..count]))
    }
}

impl Drop for BatchPool {
    fn drop(&mut self) {
        unsafe {
            for (_, events) in &self.batches {
                for &event in events {
                    self.device.device.destroy_event(event, None);
                }
            }
            self.device.device.destroy_command_pool(self.pool, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn unique_batches_and_events_until_reset() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        let mut pool = BatchPool::new(device.clone(), device.queues.graphics)?;
        let mut commands = HashSet::new();
        let mut handles = HashSet::new();
        for count in 33..45 {
            let (cmd, events) = pool.next(count)?;
            assert!(commands.insert(cmd));
            assert_eq!(events.len(), count as usize);
            assert!(events.iter().all(|&event| handles.insert(event)));
        }
        pool.reset()?;
        let (cmd, events) = pool.next(2)?;
        assert!(commands.contains(&cmd));
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| handles.contains(event)));
        Ok(())
    }
}
