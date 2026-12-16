use crate::device::VulkanDevice;
use crate::{MemoryClass, MemoryLocation, memory::DeviceAllocation};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

/// Device or host-visible Vulkan buffer backed by `gpu-allocator`, with optional 64-bit BDA.
pub struct GpuBuffer {
    pub handle: vk::Buffer,
    pub usage: vk::BufferUsageFlags,
    pub size: u64,
    pub device_address: u64,
    allocation: Option<DeviceAllocation>,
    pub device: Arc<VulkanDevice>,
}

impl GpuBuffer {
    pub fn new(
        device: Arc<VulkanDevice>,
        class: MemoryClass,
        name: &str,
        size: u64,
        usage: vk::BufferUsageFlags,
        location: MemoryLocation,
    ) -> Result<Self> {
        let size = size.max(16);
        let usage = usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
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
            && usage
                .intersects(vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC)
        {
            qfams[qf_len] = device.queues.transfer;
            qf_len += 1;
        }
        let info = if qf_len > 1 {
            vk::BufferCreateInfo::default()
                .size(size)
                .usage(usage)
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&qfams[..qf_len])
        } else {
            vk::BufferCreateInfo::default()
                .size(size)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
        };
        let handle = unsafe { device.device.create_buffer(&info, None) }
            .with_context(|| format!("create VkBuffer '{name}' ({size} B)"))?;
        let reqs = unsafe { device.device.get_buffer_memory_requirements(handle) };

        let mut buffer = Self {
            handle,
            size,
            device_address: 0,
            usage,
            allocation: None,
            device,
        };
        let alloc = buffer
            .allocation
            .insert(buffer.device.allocate(class, name, reqs, location, true)?)
            .raw();
        unsafe {
            buffer
                .device
                .device
                .bind_buffer_memory(handle, alloc.memory(), alloc.offset())
                .with_context(|| format!("bind VkBuffer '{name}'"))?;
            let addr = vk::BufferDeviceAddressInfo::default().buffer(handle);
            buffer.device_address = buffer.device.device.get_buffer_device_address(&addr);
        }
        buffer
            .device
            .validation
            .bind_buffer(&buffer, name, buffer.allocation.as_ref().unwrap().id);
        Ok(buffer)
    }

    pub fn memory_class(&self) -> MemoryClass {
        self.allocation.as_ref().expect("bound buffer").class()
    }

    pub fn write_mapped(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let alloc = self.allocation.as_mut().context("missing allocation")?;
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
        let alloc = self.allocation.as_ref().context("missing allocation")?;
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

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        if self.device_address != 0 {
            self.device.release_buffer(self.handle);
        }
        unsafe {
            self.device.device.destroy_buffer(self.handle, None);
        }
    }
}

mod images;
pub use images::{GpuImage, TransientImage, TransientMemoryHeap, align_up_u64};

/// Global Bindless Descriptor Heap (single long-lived DescriptorSet bound once per pass).
/// - Binding 0: `SAMPLED_IMAGE[4096]`
/// - Binding 1: `STORAGE_IMAGE[1024]`
/// - Binding 2: `SAMPLER[64]`
///
/// All buffers are addressed directly via 64-bit Buffer Device Address (BDA) in push constants.
pub struct BindlessHeap {
    pub device: Arc<VulkanDevice>,
    pub pool: vk::DescriptorPool,
    pub set_layout: vk::DescriptorSetLayout,
    pub set: vk::DescriptorSet,
    pub pipeline_layout: vk::PipelineLayout,
    pub linear_sampler: vk::Sampler,
    pub nearest_sampler: vk::Sampler,
    pub linear_clamp_aniso_sampler: vk::Sampler,
    pub linear_clamp_sampler: vk::Sampler,
    next_sampled: AtomicU32,
    next_storage: AtomicU32,
    next_sampler: AtomicU32,
    /// Timeline-gated Free-List preventing descriptor exhaustion on resize / streaming eviction!
    free_sampled: Mutex<Vec<u32>>,
    free_storage: Mutex<Vec<u32>>,
    retired_sampled: Mutex<Vec<(u64, u32)>>,
    retired_storage: Mutex<Vec<(u64, u32)>>,
}

impl BindlessHeap {
    pub const MAX_SAMPLED_IMAGES: u32 = 4096;
    pub const MAX_STORAGE_IMAGES: u32 = 1024;
    pub const MAX_SAMPLERS: u32 = 64;
    pub const PUSH_CONSTANT_BYTES: u32 = 128;

    pub fn new(device: Arc<VulkanDevice>) -> Result<Arc<Self>> {
        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(Self::MAX_SAMPLED_IMAGES)
                .stage_flags(vk::ShaderStageFlags::ALL),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(Self::MAX_STORAGE_IMAGES)
                .stage_flags(vk::ShaderStageFlags::ALL),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::SAMPLER)
                .descriptor_count(Self::MAX_SAMPLERS)
                .stage_flags(vk::ShaderStageFlags::ALL),
        ];

        let binding_flags = [
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING,
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING,
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING,
        ];
        let mut ext_flags =
            vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
            .bindings(&bindings)
            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
            .push_next(&mut ext_flags);
        let set_layout = unsafe {
            device
                .device
                .create_descriptor_set_layout(&layout_info, None)
        }?;

        let pool_sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                descriptor_count: Self::MAX_SAMPLED_IMAGES,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::STORAGE_IMAGE,
                descriptor_count: Self::MAX_STORAGE_IMAGES,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLER,
                descriptor_count: Self::MAX_SAMPLERS,
            },
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
            .max_sets(1)
            .pool_sizes(&pool_sizes);
        let pool = unsafe { device.device.create_descriptor_pool(&pool_info, None) }?;

        let layouts = [set_layout];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        let set = unsafe { device.device.allocate_descriptor_sets(&alloc_info) }?[0];

        let pc_range = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::ALL,
            offset: 0,
            size: Self::PUSH_CONSTANT_BYTES,
        }];
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&layouts)
            .push_constant_ranges(&pc_range);
        let pipeline_layout = unsafe { device.device.create_pipeline_layout(&pl_info, None) }?;

        let linear_sampler = unsafe {
            device.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::REPEAT)
                    .address_mode_v(vk::SamplerAddressMode::REPEAT)
                    .address_mode_w(vk::SamplerAddressMode::REPEAT)
                    .anisotropy_enable(true)
                    .max_anisotropy(8.0)
                    .max_lod(vk::LOD_CLAMP_NONE),
                None,
            )
        }?;

        let nearest_sampler = unsafe {
            device.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST)
                    .min_filter(vk::Filter::NEAREST)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
        }?;

        // Slot 2: Linear + ClampToEdge + 8× Anisotropy for bordered SVT Physical Tile Atlases!
        let linear_clamp_aniso_sampler = unsafe {
            device.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .anisotropy_enable(true)
                    .max_anisotropy(8.0)
                    .max_lod(vk::LOD_CLAMP_NONE),
                None,
            )
        }?;

        let linear_clamp_sampler = unsafe {
            device.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(vk::LOD_CLAMP_NONE),
                None,
            )
        }?;

        let heap = Arc::new(Self {
            device,
            pool,
            set_layout,
            set,
            pipeline_layout,
            linear_sampler,
            nearest_sampler,
            linear_clamp_aniso_sampler,
            linear_clamp_sampler,
            next_sampled: AtomicU32::new(0),
            next_storage: AtomicU32::new(0),
            next_sampler: AtomicU32::new(0),
            free_sampled: Mutex::new(Vec::new()),
            free_storage: Mutex::new(Vec::new()),
            retired_sampled: Mutex::new(Vec::new()),
            retired_storage: Mutex::new(Vec::new()),
        });

        // Register built-in samplers at fixed indices 0, 1, 2, 3
        heap.register_sampler(linear_sampler);
        heap.register_sampler(nearest_sampler);
        heap.register_sampler(linear_clamp_aniso_sampler);
        heap.register_sampler(linear_clamp_sampler);
        Ok(heap)
    }

    pub fn register_sampled_image(&self, view: vk::ImageView, layout: vk::ImageLayout) -> u32 {
        let slot = if let Some(reused) = self.free_sampled.lock().unwrap().pop() {
            reused
        } else {
            self.next_sampled.fetch_add(1, Ordering::Relaxed)
        };
        assert!(
            slot < Self::MAX_SAMPLED_IMAGES,
            "Bindless sampled image heap full"
        );
        self.device.validation.binding(self.set, 0, slot, view);
        self.write_sampled_image(slot, view, layout);
        slot
    }

    /// Schedule a sampled bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_sampled_image(&self, slot: u32, retire_timeline: u64) {
        if slot < Self::MAX_SAMPLED_IMAGES
            && self
                .device
                .validation
                .retire(self.set, 0, slot, retire_timeline)
        {
            self.retired_sampled
                .lock()
                .unwrap()
                .push((retire_timeline, slot));
        }
    }

    fn write_sampled_image(&self, slot: u32, view: vk::ImageView, layout: vk::ImageLayout) {
        let img = [vk::DescriptorImageInfo::default()
            .image_view(view)
            .image_layout(layout)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(0)
            .dst_array_element(slot)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
    }

    pub fn register_storage_image(&self, view: vk::ImageView) -> u32 {
        let slot = if let Some(reused) = self.free_storage.lock().unwrap().pop() {
            reused
        } else {
            self.next_storage.fetch_add(1, Ordering::Relaxed)
        };
        assert!(
            slot < Self::MAX_STORAGE_IMAGES,
            "Bindless storage image heap full"
        );
        self.device.validation.binding(self.set, 1, slot, view);
        self.write_storage_image(slot, view);
        slot
    }

    /// Schedule a storage bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_storage_image(&self, slot: u32, retire_timeline: u64) {
        if slot < Self::MAX_STORAGE_IMAGES
            && self
                .device
                .validation
                .retire(self.set, 1, slot, retire_timeline)
        {
            self.retired_storage
                .lock()
                .unwrap()
                .push((retire_timeline, slot));
        }
    }

    /// Reclaim all retired sampled/storage bindless slots whose timeline has completed on the GPU.
    pub fn reclaim_completed(&self, completed_timeline: u64) -> usize {
        let mut reclaimed = 0usize;
        {
            let mut retired = self.retired_sampled.lock().unwrap();
            let mut free = self.free_sampled.lock().unwrap();
            retired.retain(|&(tl, slot)| {
                if tl <= completed_timeline {
                    self.device
                        .validation
                        .reclaim(self.set, 0, slot, completed_timeline);
                    free.push(slot);
                    reclaimed += 1;
                    false
                } else {
                    true
                }
            });
        }
        {
            let mut retired = self.retired_storage.lock().unwrap();
            let mut free = self.free_storage.lock().unwrap();
            retired.retain(|&(tl, slot)| {
                if tl <= completed_timeline {
                    self.device
                        .validation
                        .reclaim(self.set, 1, slot, completed_timeline);
                    free.push(slot);
                    reclaimed += 1;
                    false
                } else {
                    true
                }
            });
        }
        reclaimed
    }

    fn write_storage_image(&self, slot: u32, view: vk::ImageView) {
        let img = [vk::DescriptorImageInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::GENERAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(1)
            .dst_array_element(slot)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
    }

    pub fn register_sampler(&self, sampler: vk::Sampler) -> u32 {
        let slot = self.next_sampler.fetch_add(1, Ordering::Relaxed);
        assert!(slot < Self::MAX_SAMPLERS, "Bindless sampler heap full");
        let img = [vk::DescriptorImageInfo::default().sampler(sampler)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.set)
            .dst_binding(2)
            .dst_array_element(slot)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
        slot
    }
}

impl Drop for BindlessHeap {
    fn drop(&mut self) {
        self.device.release_heap(self.set);
        unsafe {
            self.device
                .device
                .destroy_sampler(self.linear_sampler, None);
            self.device
                .device
                .destroy_sampler(self.nearest_sampler, None);
            self.device
                .device
                .destroy_sampler(self.linear_clamp_aniso_sampler, None);
            self.device
                .device
                .destroy_sampler(self.linear_clamp_sampler, None);
            self.device
                .device
                .destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .device
                .destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

/// Persistent host-mapped staging ring buffer for zero-allocation DMA uploads
/// via the Dedicated Transfer Queue. Uses monotonic 64-bit head/tail cursors
/// so full-wrap boundary allocations can never alias or overwrite live bytes.
pub struct StagingRingBuffer {
    pub buffer: GpuBuffer,
    pub capacity: u64,
    /// Monotonic total bytes advanced (including alignment & wrap padding).
    pub head: u64,
    /// Monotonic total bytes retired by completed GPU timeline submissions.
    pub tail: u64,
    /// Pending retirements `(timeline_value, monotonic_head_after_submit)`.
    retirements: Vec<(u64, u64)>,
}

#[derive(Clone, Copy, Debug)]
pub struct StagingAllocation {
    pub buffer: vk::Buffer,
    pub offset: u64,
    pub size: u64,
}

impl StagingRingBuffer {
    pub fn new(device: Arc<VulkanDevice>, capacity_bytes: u64) -> Result<Self> {
        let buffer = GpuBuffer::new(
            device,
            MemoryClass::Upload,
            "StagingRingBuffer",
            capacity_bytes,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        Ok(Self {
            buffer,
            capacity: capacity_bytes,
            head: 0,
            tail: 0,
            retirements: Vec::new(),
        })
    }

    pub fn reclaim(&mut self, completed_timeline: u64) {
        let mut i = 0;
        while i < self.retirements.len() {
            if self.retirements[i].0 <= completed_timeline {
                self.tail = self.tail.max(self.retirements[i].1);
                i += 1;
            } else {
                break;
            }
        }
        if i > 0 {
            self.retirements.drain(0..i);
        }
    }

    pub fn allocate_and_write(
        &mut self,
        data: &[u8],
        align: u64,
    ) -> Result<Option<StagingAllocation>> {
        let size = data.len() as u64;
        if size == 0 || size > self.capacity {
            return Ok(None);
        }
        let align = align.max(16);
        let aligned_head = align_up_u64(self.head, align);
        let mut phys_off = aligned_head % self.capacity;
        let start = if phys_off + size > self.capacity {
            let pad = self.capacity - phys_off;
            phys_off = 0;
            aligned_head + pad
        } else {
            aligned_head
        };
        let end = start + size;
        if end.saturating_sub(self.tail) > self.capacity {
            return Ok(None);
        }

        self.buffer.write_mapped(phys_off as usize, data)?;
        self.head = end;
        Ok(Some(StagingAllocation {
            buffer: self.buffer.handle,
            offset: phys_off,
            size,
        }))
    }

    pub fn mark_submitted(&mut self, timeline_value: u64) {
        self.retirements.push((timeline_value, self.head));
    }

    /// Remaining free bytes in the ring buffer available before wrapping into unretired GPU reads.
    #[inline]
    pub fn available_bytes(&self) -> u64 {
        self.capacity
            .saturating_sub(self.head.saturating_sub(self.tail))
    }
}

/// Tracks GPU frame lease for each 64 KiB physical virtual page so pages are never
/// evicted while still referenced by an in-flight GPU frame.
#[derive(Clone, Copy, Debug)]
pub struct PageLease {
    pub physical_page: u32,
    pub unit_id: u32,
    pub last_used_timeline: u64,
}

impl PageLease {
    #[inline]
    pub fn is_evictable(&self, completed_timeline: u64) -> bool {
        self.last_used_timeline <= completed_timeline
    }
}

/// Counts timeline records. A single record can own many allocations.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeletionStats {
    pub pending: usize,
    pub drained_total: u64,
}

#[derive(Default)]
struct Deletions {
    items: Vec<(u64, Box<dyn Send + 'static>)>,
    drained_total: u64,
}

/// Timeline-gated deferred deletion queue owned by the RHI Thread.
/// Prevents GPU use-after-free when destroying buffers, images, or pipelines.
#[derive(Default)]
pub struct DeferredDeletionQueue {
    queue: Mutex<Deletions>,
}

impl DeferredDeletionQueue {
    pub fn push<T: Send + 'static>(&self, retire_timeline: u64, resource: T) {
        self.queue
            .lock()
            .unwrap()
            .items
            .push((retire_timeline, Box::new(resource)));
    }

    pub fn stats(&self) -> DeletionStats {
        let queue = self.queue.lock().unwrap();
        DeletionStats {
            pending: queue.items.len(),
            drained_total: queue.drained_total,
        }
    }

    pub fn collect(&self, completed_timeline: u64) -> usize {
        // Dropping a resource may acquire the device allocator lock or queue
        // another retirement. Release the queue lock before running destructors.
        let mut queue = self.queue.lock().unwrap();
        let retired: Vec<_> = queue
            .items
            .extract_if(.., |(tl, _)| *tl <= completed_timeline)
            .collect();
        queue.drained_total += retired.len() as u64;
        drop(queue);
        retired.len()
    }
}
