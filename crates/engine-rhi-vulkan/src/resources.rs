use crate::device::VulkanDevice;
use anyhow::{Context, Result, ensure};
use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

/// Device or host-visible Vulkan buffer backed by `gpu-allocator`, with optional 64-bit BDA.
pub struct GpuBuffer {
    pub handle: vk::Buffer,
    pub size: u64,
    pub device_address: u64,
    pub allocation: Option<Allocation>,
    pub device: Arc<VulkanDevice>,
}

impl GpuBuffer {
    pub fn new(
        device: Arc<VulkanDevice>,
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
            && usage.intersects(
                vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC,
            )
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

        let allocation = device
            .allocator
            .lock()
            .unwrap()
            .as_mut()
            .context("allocator dropped")?
            .allocate(&AllocationCreateDesc {
                name,
                requirements: reqs,
                location,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| anyhow::anyhow!("gpu-allocator buffer '{name}' failed: {e}"))?;

        unsafe {
            device
                .device
                .bind_buffer_memory(handle, allocation.memory(), allocation.offset())?;
        }
        let addr_info = vk::BufferDeviceAddressInfo::default().buffer(handle);
        let device_address = unsafe { device.device.get_buffer_device_address(&addr_info) };

        Ok(Self {
            handle,
            size,
            device_address,
            allocation: Some(allocation),
            device,
        })
    }

    pub fn write_mapped(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let alloc = self.allocation.as_mut().context("missing allocation")?;
        let slice = alloc
            .mapped_slice_mut()
            .context("buffer is not host-mapped")?;
        ensure!(
            offset + bytes.len() <= slice.len(),
            "write_mapped out of range ({offset} + {} > {})",
            bytes.len(),
            slice.len()
        );
        slice[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    pub fn read_mapped(&self) -> Result<&[u8]> {
        let alloc = self.allocation.as_ref().context("missing allocation")?;
        alloc.mapped_slice().context("buffer is not host-mapped")
    }
}

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        if let Some(alloc) = self.allocation.take()
            && let Some(allocator) = self.device.allocator.lock().unwrap().as_mut()
        {
            let _ = allocator.free(alloc);
        }
        unsafe {
            self.device.device.destroy_buffer(self.handle, None);
        }
    }
}

/// Shared Vulkan 1.3 physical VRAM heap backing multiple lifetime-disjoint transient `GpuImage`s
/// via `VK_IMAGE_CREATE_ALIAS_BIT` + `vkBindImageMemory` (UE 5.7 `FRHITransientResourceAllocator` pattern!).
pub struct TransientMemoryHeap {
    pub name: String,
    pub allocation: Option<Allocation>,
    pub size_bytes: u64,
    pub unaliased_total_bytes: u64,
    pub device: Arc<VulkanDevice>,
}

impl TransientMemoryHeap {
    /// Allocate ONE physical `GpuOnly` device memory block sized to `max(offset + reqs.size)` across
    /// all aliased images, then bind every `VkImage` to its non-overlapping/aliased sub-offset!
    pub fn allocate_and_bind_images(
        device: Arc<VulkanDevice>,
        name: &str,
        bindings: &[(vk::Image, vk::MemoryRequirements, u64)],
    ) -> Result<Arc<Self>> {
        ensure!(!bindings.is_empty(), "TransientMemoryHeap requires at least one image");
        let mut total_size = 0u64;
        let mut unaliased = 0u64;
        let mut max_align = 1u64;
        let mut mem_type_bits = u32::MAX;
        for &(_, reqs, sub_off) in bindings {
            let aligned_off = align_up_u64(sub_off, reqs.alignment.max(1));
            total_size = total_size.max(aligned_off + reqs.size);
            unaliased += reqs.size;
            max_align = max_align.max(reqs.alignment.max(1));
            mem_type_bits &= reqs.memory_type_bits;
        }
        ensure!(
            mem_type_bits != 0,
            "TransientMemoryHeap '{name}' images have incompatible Vulkan memory_type_bits"
        );
        let heap_reqs = vk::MemoryRequirements {
            size: total_size,
            alignment: max_align,
            memory_type_bits: mem_type_bits,
        };
        let allocation = device
            .allocator
            .lock()
            .unwrap()
            .as_mut()
            .context("allocator dropped")?
            .allocate(&AllocationCreateDesc {
                name,
                requirements: heap_reqs,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| anyhow::anyhow!("gpu-allocator transient heap '{name}' failed: {e}"))?;

        for &(img, reqs, sub_off) in bindings {
            let aligned_off = align_up_u64(sub_off, reqs.alignment.max(1));
            unsafe {
                device
                    .device
                    .bind_image_memory(img, allocation.memory(), allocation.offset() + aligned_off)?;
            }
        }

        Ok(Arc::new(Self {
            name: name.to_string(),
            allocation: Some(allocation),
            size_bytes: total_size,
            unaliased_total_bytes: unaliased,
            device,
        }))
    }
}

impl Drop for TransientMemoryHeap {
    fn drop(&mut self) {
        if let Some(alloc) = self.allocation.take()
            && let Some(allocator) = self.device.allocator.lock().unwrap().as_mut()
        {
            let _ = allocator.free(alloc);
        }
    }
}

#[inline]
pub fn align_up_u64(val: u64, align: u64) -> u64 {
    let a = align.max(1);
    val.div_ceil(a) * a
}

/// Device-local 2D Vulkan image + default view backed by `gpu-allocator` or an aliased `TransientMemoryHeap`.
pub struct GpuImage {
    pub handle: vk::Image,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub extent: vk::Extent3D,
    pub aspect: vk::ImageAspectFlags,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub allocation: Option<Allocation>,
    /// Optional shared physical VRAM heap for `VK_IMAGE_CREATE_ALIAS_BIT` transient targets.
    /// Dropped AFTER `Drop::drop` destroys `self.handle` & `self.view`!
    pub transient_heap: Option<Arc<TransientMemoryHeap>>,
    pub device: Arc<VulkanDevice>,
}

fn image_queue_families(
    device: &VulkanDevice,
    usage: vk::ImageUsageFlags,
) -> ([u32; 3], usize) {
    let mut qfams = [0u32; 3];
    let mut len = 0usize;
    qfams[len] = device.queues.graphics;
    len += 1;
    // Allow Async Compute sharing on compute/storage images (keep Depth attachments EXCLUSIVE for Z-compression!)
    if device.queues.has_dedicated_compute
        && device.queues.compute != device.queues.graphics
        && !usage.contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
        && usage.intersects(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED)
    {
        qfams[len] = device.queues.compute;
        len += 1;
    }
    if device.queues.transfer != device.queues.graphics
        && device.queues.transfer != device.queues.compute
        && usage.intersects(
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
        )
    {
        qfams[len] = device.queues.transfer;
        len += 1;
    }
    (qfams, len)
}

impl GpuImage {
    /// Create an unbacked `VK_IMAGE_CREATE_ALIAS_BIT` 2D `VkImage` + query its exact memory requirements
    /// for packing into a shared `TransientMemoryHeap`!
    #[allow(clippy::too_many_arguments)]
    pub fn create_unbacked_aliased_2d(
        device: &VulkanDevice,
        name: &str,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mip_levels: u32,
    ) -> Result<(vk::Image, vk::MemoryRequirements)> {
        let extent = vk::Extent3D {
            width: width.max(1),
            height: height.max(1),
            depth: 1,
        };
        let (qfams, qf_len) = image_queue_families(device, usage);
        let mut info = vk::ImageCreateInfo::default()
            .flags(vk::ImageCreateFlags::ALIAS)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent)
            .mip_levels(mip_levels.max(1))
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        if qf_len > 1 {
            info = info
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&qfams[..qf_len]);
        } else {
            info = info.sharing_mode(vk::SharingMode::EXCLUSIVE);
        }
        let handle = unsafe { device.device.create_image(&info, None) }
            .with_context(|| format!("create aliased VkImage '{name}'"))?;
        let reqs = unsafe { device.device.get_image_memory_requirements(handle) };
        Ok((handle, reqs))
    }

    /// Wrap an already-bound aliased `VkImage` into a full `GpuImage` holding an `Arc<TransientMemoryHeap>`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_bound_aliased_2d(
        device: Arc<VulkanDevice>,
        name: &str,
        handle: vk::Image,
        width: u32,
        height: u32,
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
        mip_levels: u32,
        transient_heap: Arc<TransientMemoryHeap>,
    ) -> Result<Self> {
        let mips = mip_levels.max(1);
        let view_info = vk::ImageViewCreateInfo::default()
            .image(handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: mips,
                base_array_layer: 0,
                layer_count: 1,
            });
        let view = unsafe { device.device.create_image_view(&view_info, None) }
            .with_context(|| format!("create aliased VkImageView '{name}'"))?;
        Ok(Self {
            handle,
            view,
            format,
            extent: vk::Extent3D {
                width: width.max(1),
                height: height.max(1),
                depth: 1,
            },
            aspect,
            mip_levels: mips,
            array_layers: 1,
            allocation: None,
            transient_heap: Some(transient_heap),
            device,
        })
    }

    /// Create a single-mip `VkImageView` for per-subresource sampling/storage (e.g., 6-mip Bloom pyramid).
    pub fn create_mip_view(&self, mip_level: u32) -> Result<vk::ImageView> {
        ensure!(
            mip_level < self.mip_levels,
            "mip_level {mip_level} out of bounds ({})",
            self.mip_levels
        );
        let view_info = vk::ImageViewCreateInfo::default()
            .image(self.handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(self.format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: self.aspect,
                base_mip_level: mip_level,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        let view = unsafe { self.device.device.create_image_view(&view_info, None) }
            .with_context(|| format!("create single-mip VkImageView (mip {mip_level})"))?;
        Ok(view)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_2d(
        device: Arc<VulkanDevice>,
        name: &str,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        mip_levels: u32,
    ) -> Result<Self> {
        let extent = vk::Extent3D {
            width: width.max(1),
            height: height.max(1),
            depth: 1,
        };
        let (qfams, qf_len) = image_queue_families(&device, usage);
        let info = if qf_len > 1 {
            vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(extent)
                .mip_levels(mip_levels.max(1))
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(usage)
                .sharing_mode(vk::SharingMode::CONCURRENT)
                .queue_family_indices(&qfams[..qf_len])
                .initial_layout(vk::ImageLayout::UNDEFINED)
        } else {
            vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(extent)
                .mip_levels(mip_levels.max(1))
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
        };

        let handle = unsafe { device.device.create_image(&info, None) }
            .with_context(|| format!("create VkImage '{name}'"))?;
        let reqs = unsafe { device.device.get_image_memory_requirements(handle) };

        let allocation = device
            .allocator
            .lock()
            .unwrap()
            .as_mut()
            .context("allocator dropped")?
            .allocate(&AllocationCreateDesc {
                name,
                requirements: reqs,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| anyhow::anyhow!("gpu-allocator image '{name}' failed: {e}"))?;

        unsafe {
            device
                .device
                .bind_image_memory(handle, allocation.memory(), allocation.offset())?;
        }

        let view_info = vk::ImageViewCreateInfo::default()
            .image(handle)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: mip_levels.max(1),
                base_array_layer: 0,
                layer_count: 1,
            });
        let view = unsafe { device.device.create_image_view(&view_info, None) }
            .with_context(|| format!("create VkImageView '{name}'"))?;

        Ok(Self {
            handle,
            view,
            format,
            extent,
            aspect,
            mip_levels: mip_levels.max(1),
            array_layers: 1,
            allocation: Some(allocation),
            transient_heap: None,
            device,
        })
    }

    /// Create a 2D array (or cubemap) image with `array_layers >= 1`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_2d_array(
        device: Arc<VulkanDevice>,
        name: &str,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        mip_levels: u32,
        array_layers: u32,
        cube_compatible: bool,
    ) -> Result<Self> {
        let extent = vk::Extent3D {
            width: width.max(1),
            height: height.max(1),
            depth: 1,
        };
        let layers = array_layers.max(1);
        let flags = if cube_compatible {
            vk::ImageCreateFlags::CUBE_COMPATIBLE
        } else {
            vk::ImageCreateFlags::empty()
        };
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent)
            .mip_levels(mip_levels.max(1))
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let handle = unsafe { device.device.create_image(&info, None) }
            .with_context(|| format!("create VkImage array '{name}'"))?;
        let reqs = unsafe { device.device.get_image_memory_requirements(handle) };

        let allocation = device
            .allocator
            .lock()
            .unwrap()
            .as_mut()
            .context("allocator dropped")?
            .allocate(&AllocationCreateDesc {
                name,
                requirements: reqs,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| anyhow::anyhow!("gpu-allocator image array '{name}' failed: {e}"))?;

        unsafe {
            device
                .device
                .bind_image_memory(handle, allocation.memory(), allocation.offset())?;
        }

        let view_type = if cube_compatible && layers == 6 {
            vk::ImageViewType::CUBE
        } else {
            vk::ImageViewType::TYPE_2D_ARRAY
        };
        let view_info = vk::ImageViewCreateInfo::default()
            .image(handle)
            .view_type(view_type)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: mip_levels.max(1),
                base_array_layer: 0,
                layer_count: layers,
            });
        let view = unsafe { device.device.create_image_view(&view_info, None) }
            .with_context(|| format!("create VkImageView array '{name}'"))?;

        Ok(Self {
            handle,
            view,
            format,
            extent,
            aspect,
            mip_levels: mip_levels.max(1),
            array_layers: layers,
            allocation: Some(allocation),
            transient_heap: None,
            device,
        })
    }
}

impl Drop for GpuImage {
    fn drop(&mut self) {
        unsafe {
            self.device.device.destroy_image_view(self.view, None);
        }
        if let Some(alloc) = self.allocation.take()
            && let Some(allocator) = self.device.allocator.lock().unwrap().as_mut()
        {
            let _ = allocator.free(alloc);
        }
        unsafe {
            self.device.device.destroy_image(self.handle, None);
        }
    }
}

/// Global Bindless Descriptor Heap (single long-lived DescriptorSet bound once per pass).
/// - Binding 0: `SAMPLED_IMAGE[4096]`
/// - Binding 1: `STORAGE_IMAGE[1024]`
/// - Binding 2: `SAMPLER[64]`
/// All buffers are addressed directly via 64-bit Buffer Device Address (BDA) in push constants.
pub struct BindlessHeap {
    pub device: Arc<VulkanDevice>,
    pub pool: vk::DescriptorPool,
    pub set_layout: vk::DescriptorSetLayout,
    pub set: vk::DescriptorSet,
    pub pipeline_layout: vk::PipelineLayout,
    pub linear_sampler: vk::Sampler,
    pub nearest_sampler: vk::Sampler,
    pub shadow_sampler: vk::Sampler,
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
        let set_layout = unsafe { device.device.create_descriptor_set_layout(&layout_info, None) }?;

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

        let shadow_sampler = unsafe {
            device.device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .compare_enable(true)
                    .compare_op(vk::CompareOp::GREATER_OR_EQUAL),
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
            shadow_sampler,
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
        heap.register_sampler(shadow_sampler);
        heap.register_sampler(linear_clamp_sampler);
        Ok(heap)
    }

    pub fn register_sampled_image(&self, view: vk::ImageView, layout: vk::ImageLayout) -> u32 {
        let slot = if let Some(reused) = self.free_sampled.lock().unwrap().pop() {
            reused
        } else {
            self.next_sampled.fetch_add(1, Ordering::Relaxed)
        };
        assert!(slot < Self::MAX_SAMPLED_IMAGES, "Bindless sampled image heap full");
        self.write_sampled_image(slot, view, layout);
        slot
    }

    /// Schedule a sampled bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_sampled_image(&self, slot: u32, retire_timeline: u64) {
        if slot < Self::MAX_SAMPLED_IMAGES {
            self.retired_sampled
                .lock()
                .unwrap()
                .push((retire_timeline, slot));
        }
    }

    pub fn write_sampled_image(&self, slot: u32, view: vk::ImageView, layout: vk::ImageLayout) {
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
        assert!(slot < Self::MAX_STORAGE_IMAGES, "Bindless storage image heap full");
        self.write_storage_image(slot, view);
        slot
    }

    /// Schedule a storage bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_storage_image(&self, slot: u32, retire_timeline: u64) {
        if slot < Self::MAX_STORAGE_IMAGES {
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

    pub fn write_storage_image(&self, slot: u32, view: vk::ImageView) {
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
        unsafe {
            self.device.device.destroy_sampler(self.linear_sampler, None);
            self.device.device.destroy_sampler(self.nearest_sampler, None);
            self.device.device.destroy_sampler(self.shadow_sampler, None);
            self.device.device.destroy_sampler(self.linear_clamp_sampler, None);
            self.device.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.device.destroy_descriptor_pool(self.pool, None);
            self.device.device.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

/// Persistent host-mapped staging ring buffer for zero-allocation 64 KiB virtual page
/// DMA uploads via the Dedicated Transfer Queue.
pub struct StagingRingBuffer {
    pub buffer: GpuBuffer,
    pub capacity: u64,
    pub head: u64,
    pub tail: u64,
    /// Pending retirements `(timeline_value, new_tail_offset)`.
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
                self.tail = self.retirements[i].1;
                i += 1;
            } else {
                break;
            }
        }
        if i > 0 {
            self.retirements.drain(0..i);
        }
    }

    pub fn allocate_and_write(&mut self, data: &[u8], align: u64) -> Result<Option<StagingAllocation>> {
        let size = data.len() as u64;
        if size == 0 || size > self.capacity {
            return Ok(None);
        }
        let align = align.max(16);
        let mut offset = (self.head + align - 1) & !(align - 1);
        if offset + size > self.capacity {
            offset = 0;
        }
        // Check overlap with tail
        if self.head >= self.tail {
            if offset < self.head && offset + size > self.tail {
                return Ok(None);
            }
        } else if offset + size > self.tail {
            return Ok(None);
        }

        self.buffer.write_mapped(offset as usize, data)?;
        self.head = (offset + size) % self.capacity;
        Ok(Some(StagingAllocation {
            buffer: self.buffer.handle,
            offset,
            size,
        }))
    }

    pub fn mark_submitted(&mut self, timeline_value: u64) {
        self.retirements.push((timeline_value, self.head));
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

/// Timeline-gated deferred deletion queue owned by the RHI Thread.
/// Prevents GPU use-after-free when destroying buffers, images, or pipelines.
#[derive(Default)]
pub struct DeferredDeletionQueue {
    items: Mutex<Vec<(u64, Box<dyn Send + 'static>)>>,
}

impl DeferredDeletionQueue {
    pub fn push<T: Send + 'static>(&self, retire_timeline: u64, resource: T) {
        self.items
            .lock()
            .unwrap()
            .push((retire_timeline, Box::new(resource)));
    }

    pub fn collect(&self, completed_timeline: u64) -> usize {
        let mut guard = self.items.lock().unwrap();
        let before = guard.len();
        guard.retain(|(tl, _)| *tl > completed_timeline);
        before - guard.len()
    }
}
