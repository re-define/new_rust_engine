use crate::convert::{from_vk_buffer, vk_buffer, vk_buffer_usage};
use crate::device::VulkanDevice;
use crate::resources::TransientMemoryHeap;
use crate::{MemoryClass, MemoryLocation, memory::DeviceAllocation};
use anyhow::{Context, Result, ensure};
use ash::vk;
use engine_rhi::{BufferHandle, BufferUsage};
use std::sync::Arc;

enum BufferMemory {
    Owned(DeviceAllocation),
    Shared(Arc<TransientMemoryHeap>),
}

impl BufferMemory {
    fn allocation(&self) -> &DeviceAllocation {
        match self {
            Self::Owned(allocation) => allocation,
            Self::Shared(heap) => &heap.allocation,
        }
    }
}

/// Device or host-visible Vulkan buffer backed by `gpu-allocator` or an aliased `TransientMemoryHeap`,
/// with 64-bit BDA.
pub struct GpuBuffer {
    pub handle: BufferHandle,
    pub usage: BufferUsage,
    pub size: u64,
    pub device_address: u64,
    allocation: Option<BufferMemory>,
    pub device: Arc<VulkanDevice>,
}

impl engine_rhi::RhiBuffer for GpuBuffer {
    #[inline]
    fn handle(&self) -> BufferHandle {
        self.handle
    }
    #[inline]
    fn device_address(&self) -> u64 {
        self.device_address
    }
    #[inline]
    fn size(&self) -> u64 {
        self.size
    }
    #[inline]
    fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        GpuBuffer::write_mapped(self, offset, data)
    }
}

impl GpuBuffer {
    fn create_raw_buffer(
        device: &VulkanDevice,
        name: &str,
        size: u64,
        usage: BufferUsage,
    ) -> Result<(vk::Buffer, vk::MemoryRequirements, u64, BufferUsage)> {
        let size = size.max(16);
        let usage = usage | BufferUsage::SHADER_DEVICE_ADDRESS;
        let vk_usage = vk_buffer_usage(usage);
        // Include dedicated Async Compute & Transfer queue families in CONCURRENT sharing so RDG can
        // schedule buffers seamlessly across Graphics, AsyncCompute & Transfer queues with zero QFOT!
        let mut qfams = [0u32; 3];
        let mut qf_len = 0usize;
        qfams[qf_len] = device.queues.graphics;
        qf_len += 1;
        if device.queues.has_dedicated_compute && device.queues.compute != device.queues.graphics {
            qfams[qf_len] = device.queues.compute;
            qf_len += 1;
        }
        if device.queues.transfer != device.queues.graphics
            && device.queues.transfer != device.queues.compute
            && usage.intersects(BufferUsage::TRANSFER_DST | BufferUsage::TRANSFER_SRC)
        {
            qfams[qf_len] = device.queues.transfer;
            qf_len += 1;
        }
        let info = if qf_len > 1 {
            vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk_usage)
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&qfams[..qf_len])
        } else {
            vk::BufferCreateInfo::default()
                .size(size)
                .usage(vk_usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
        };
        let vk_handle = unsafe { device.device.create_buffer(&info, None) }
            .with_context(|| format!("create VkBuffer '{name}' ({size} B)"))?;
        let reqs = unsafe { device.device.get_buffer_memory_requirements(vk_handle) };
        Ok((vk_handle, reqs, size, usage))
    }

    pub fn new(
        device: Arc<VulkanDevice>,
        class: MemoryClass,
        name: &str,
        size: u64,
        usage: BufferUsage,
        location: MemoryLocation,
    ) -> Result<Self> {
        let (vk_handle, reqs, size, usage) = Self::create_raw_buffer(&device, name, size, usage)?;
        let mut buffer = Self {
            handle: from_vk_buffer(vk_handle),
            size,
            device_address: 0,
            usage,
            allocation: None,
            device,
        };
        let dev_alloc = buffer.device.allocate(class, name, reqs, location, true)?;
        let alloc_id = dev_alloc.id;
        let raw = buffer
            .allocation
            .insert(BufferMemory::Owned(dev_alloc))
            .allocation()
            .raw();
        unsafe {
            buffer
                .device
                .device
                .bind_buffer_memory(vk_handle, raw.memory(), raw.offset())
                .with_context(|| format!("bind VkBuffer '{name}'"))?;
            let addr = vk::BufferDeviceAddressInfo::default().buffer(vk_handle);
            buffer.device_address = buffer.device.device.get_buffer_device_address(&addr);
        }
        buffer
            .device
            .validation
            .bind_buffer(&buffer, name, alloc_id);
        Ok(buffer)
    }

    pub fn transient_heap(&self) -> Option<&TransientMemoryHeap> {
        match &self.allocation {
            Some(BufferMemory::Shared(heap)) => Some(heap),
            _ => None,
        }
    }

    pub fn memory_class(&self) -> MemoryClass {
        self.allocation
            .as_ref()
            .expect("bound buffer")
            .allocation()
            .class()
    }

    pub fn write_mapped(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let BufferMemory::Owned(alloc) = self.allocation.as_mut().context("missing allocation")?
        else {
            anyhow::bail!("aliased transient buffer is not host-mapped");
        };
        let slice = alloc
            .mapped_slice_mut()
            .context("buffer is not host-mapped")?;
        ensure!(
            offset <= self.size as usize && bytes.len() <= self.size as usize - offset,
            "write_mapped out of range ({offset} + {} > {})",
            bytes.len(),
            self.size
        );
        slice[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    pub fn read_mapped(&self) -> Result<&[u8]> {
        let alloc = self
            .allocation
            .as_ref()
            .context("missing allocation")?
            .allocation();
        // Vulkan memory requirements may pad the allocation past VkBuffer::size,
        // e.g. visibility readback at an odd viewport width and height.
        alloc
            .raw()
            .mapped_slice()
            .context("buffer is not host-mapped")?
            .get(..self.size as usize)
            .context("allocation smaller than buffer")
    }
}

/// Unbound transient GPU buffer placed at an explicit byte offset inside a shared linear
/// `TransientMemoryHeap` (with 64-bit BDA + full `ResourceValidation` aliasing checks).
pub struct TransientBuffer<'a> {
    name: &'a str,
    buffer: GpuBuffer,
    requirements: vk::MemoryRequirements,
    offset: u64,
}

impl<'a> TransientBuffer<'a> {
    pub fn new(
        device: &Arc<VulkanDevice>,
        name: &'a str,
        size: u64,
        usage: BufferUsage,
    ) -> Result<Self> {
        let (vk_handle, requirements, size, usage) =
            GpuBuffer::create_raw_buffer(device, name, size, usage)?;
        let buffer = GpuBuffer {
            handle: from_vk_buffer(vk_handle),
            usage,
            size,
            device_address: 0,
            allocation: None,
            device: Arc::clone(device),
        };
        Ok(Self {
            name,
            buffer,
            requirements,
            offset: 0,
        })
    }

    #[inline]
    pub fn at_offset(mut self, offset: u64) -> Self {
        self.offset = offset;
        self
    }

    #[inline]
    pub fn size_bytes(&self) -> u64 {
        self.requirements.size
    }

    #[inline]
    pub fn alignment_bytes(&self) -> u64 {
        self.requirements.alignment.max(1)
    }

    #[inline]
    pub fn memory_type_bits(&self) -> u32 {
        self.requirements.memory_type_bits
    }

    #[inline]
    pub fn range(&self) -> std::ops::Range<u64> {
        let start = self
            .offset
            .next_multiple_of(self.requirements.alignment.max(1));
        start..start + self.requirements.size
    }

    /// Place and bind this transient buffer inside an existing pooled linear `TransientMemoryHeap`.
    pub fn bind_into_heap(mut self, heap: Arc<TransientMemoryHeap>) -> Result<GpuBuffer> {
        let range = self.range();
        ensure!(
            heap.linear,
            "TransientBuffer '{}' requires a linear TransientMemoryHeap",
            self.name
        );
        ensure!(
            range.end <= heap.size_bytes,
            "TransientBuffer '{}' range {:?} exceeds heap capacity {}",
            self.name,
            range,
            heap.size_bytes
        );
        ensure!(
            (heap.memory_type_bits & self.requirements.memory_type_bits) != 0,
            "TransientBuffer '{}' memory_type_bits {:#x} incompatible with heap {:#x}",
            self.name,
            self.requirements.memory_type_bits,
            heap.memory_type_bits
        );
        let alloc_id = heap.allocation.id;
        let raw = self
            .buffer
            .allocation
            .insert(BufferMemory::Shared(heap))
            .allocation()
            .raw();
        let vk_handle = vk_buffer(self.buffer.handle);
        unsafe {
            self.buffer
                .device
                .device
                .bind_buffer_memory(vk_handle, raw.memory(), raw.offset() + range.start)
                .with_context(|| format!("bind aliased VkBuffer '{}'", self.name))?;
            let addr = vk::BufferDeviceAddressInfo::default().buffer(vk_handle);
            self.buffer.device_address = self.buffer.device.device.get_buffer_device_address(&addr);
        }
        self.buffer.device.validation.bind_aliased_buffer(
            &self.buffer,
            self.name,
            alloc_id,
            range.start,
            self.requirements.size,
        );
        Ok(self.buffer)
    }
}

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        if self.device_address != 0 {
            self.device.release_buffer(self.handle);
        }
        unsafe {
            self.device
                .device
                .destroy_buffer(vk_buffer(self.handle), None);
        }
    }
}
