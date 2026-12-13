use crate::device::VulkanDevice;
use anyhow::{Context, Result, ensure};
use ash::vk;
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme},
};
use std::{ops::Range, sync::Arc};

/// One device allocation shared by images with compatible memory requirements.
pub struct TransientMemoryHeap {
    pub name: String,
    pub allocation: Option<Allocation>,
    pub size_bytes: u64,
    pub unaliased_total_bytes: u64,
    pub device: Arc<VulkanDevice>,
}

impl TransientMemoryHeap {
    /// Bind images at their aligned byte offsets within one allocation.
    pub fn allocate_and_bind_images(
        device: Arc<VulkanDevice>,
        name: &str,
        bindings: &[(vk::Image, vk::MemoryRequirements, u64)],
    ) -> Result<Arc<Self>> {
        ensure!(
            !bindings.is_empty(),
            "TransientMemoryHeap requires at least one image"
        );
        let mut total_size = 0u64;
        let mut unaliased = 0u64;
        let mut max_align = 1u64;
        let mut mem_type_bits = u32::MAX;
        for &(_, reqs, sub_off) in bindings {
            total_size = total_size.max(binding_range(reqs, sub_off).end);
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

        // Own the allocation before the first fallible bind.
        let memory = unsafe { allocation.memory() };
        let base = allocation.offset();
        let heap = Arc::new(Self {
            name: name.to_string(),
            allocation: Some(allocation),
            size_bytes: total_size,
            unaliased_total_bytes: unaliased,
            device,
        });
        for &(img, reqs, sub_off) in bindings {
            let offset = binding_range(reqs, sub_off).start;
            unsafe {
                heap.device
                    .device
                    .bind_image_memory(img, memory, base + offset)?;
            }
        }
        Ok(heap)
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

fn binding_range(reqs: vk::MemoryRequirements, earliest: u64) -> Range<u64> {
    let start = align_up_u64(earliest, reqs.alignment);
    start..start + reqs.size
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

fn image_queue_families(device: &VulkanDevice, usage: vk::ImageUsageFlags) -> ([u32; 3], usize) {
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
        && usage.intersects(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC)
    {
        qfams[len] = device.queues.transfer;
        len += 1;
    }
    (qfams, len)
}

fn extent_2d(width: u32, height: u32) -> vk::Extent3D {
    vk::Extent3D {
        width: width.max(1),
        height: height.max(1),
        depth: 1,
    }
}

fn create_view(
    device: &VulkanDevice,
    image: vk::Image,
    format: vk::Format,
    aspect: vk::ImageAspectFlags,
    base_mip_level: u32,
    level_count: u32,
) -> Result<vk::ImageView> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: aspect,
            base_mip_level,
            level_count,
            base_array_layer: 0,
            layer_count: 1,
        });
    Ok(unsafe { device.device.create_image_view(&info, None) }?)
}

impl GpuImage {
    fn own_2d(
        device: Arc<VulkanDevice>,
        handle: vk::Image,
        extent: vk::Extent3D,
        format: vk::Format,
        aspect: vk::ImageAspectFlags,
        mip_levels: u32,
    ) -> Self {
        Self {
            handle,
            view: vk::ImageView::null(),
            format,
            extent,
            aspect,
            mip_levels: mip_levels.max(1),
            array_layers: 1,
            allocation: None,
            transient_heap: None,
            device,
        }
    }

    fn create_image(
        device: &VulkanDevice,
        name: &str,
        extent: vk::Extent3D,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mip_levels: u32,
        flags: vk::ImageCreateFlags,
    ) -> Result<(vk::Image, vk::MemoryRequirements)> {
        let (qfams, qf_len) = image_queue_families(device, usage);
        let mut info = vk::ImageCreateInfo::default()
            .flags(flags)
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
            .with_context(|| format!("create VkImage '{name}'"))?;
        let reqs = unsafe { device.device.get_image_memory_requirements(handle) };
        Ok((handle, reqs))
    }

    /// Allocate an unbound aliasable image for callers managing the heap directly.
    pub fn create_unbacked_aliased_2d(
        device: &VulkanDevice,
        name: &str,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mip_levels: u32,
    ) -> Result<(vk::Image, vk::MemoryRequirements)> {
        Self::create_image(
            device,
            name,
            extent_2d(width, height),
            format,
            usage,
            mip_levels,
            vk::ImageCreateFlags::ALIAS,
        )
    }

    /// Take ownership of a bound image on success. The caller still owns it on error.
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
        let view = create_view(&device, handle, format, aspect, 0, mips)
            .with_context(|| format!("create aliased VkImageView '{name}'"))?;
        let mut image = Self::own_2d(
            device,
            handle,
            extent_2d(width, height),
            format,
            aspect,
            mips,
        );
        image.view = view;
        image.transient_heap = Some(transient_heap);
        Ok(image)
    }

    /// Create a single-mip `VkImageView` for per-subresource sampling/storage (e.g., 6-mip Bloom pyramid).
    pub fn create_mip_view(&self, mip_level: u32) -> Result<vk::ImageView> {
        ensure!(
            mip_level < self.mip_levels,
            "mip_level {mip_level} out of bounds ({})",
            self.mip_levels
        );
        create_view(
            &self.device,
            self.handle,
            self.format,
            self.aspect,
            mip_level,
            1,
        )
        .with_context(|| format!("create single-mip VkImageView (mip {mip_level})"))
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
        let extent = extent_2d(width, height);
        let (handle, reqs) = Self::create_image(
            &device,
            name,
            extent,
            format,
            usage,
            mip_levels,
            vk::ImageCreateFlags::empty(),
        )?;
        let mut image = Self::own_2d(
            Arc::clone(&device),
            handle,
            extent,
            format,
            aspect,
            mip_levels,
        );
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

        let memory = unsafe { allocation.memory() };
        let offset = allocation.offset();
        image.allocation = Some(allocation);
        unsafe {
            device.device.bind_image_memory(handle, memory, offset)?;
        }
        image.view = create_view(&device, handle, format, aspect, 0, image.mip_levels)
            .with_context(|| format!("create VkImageView '{name}'"))?;
        Ok(image)
    }
}

impl Drop for GpuImage {
    fn drop(&mut self) {
        unsafe {
            self.device.device.destroy_image_view(self.view, None);
            self.device.device.destroy_image(self.handle, None);
        }
        if let Some(alloc) = self.allocation.take()
            && let Some(allocator) = self.device.allocator.lock().unwrap().as_mut()
        {
            let _ = allocator.free(alloc);
        }
    }
}

/// Image owned before binding. An early exit releases every created handle,
/// including those for which no view has been created yet.
pub struct TransientImage<'a> {
    name: &'a str,
    image: GpuImage,
    requirements: vk::MemoryRequirements,
    offset: u64,
}

impl<'a> TransientImage<'a> {
    pub fn color_2d(
        device: &Arc<VulkanDevice>,
        name: &'a str,
        [width, height]: [u32; 2],
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mip_levels: u32,
    ) -> Result<Self> {
        let (handle, requirements) = GpuImage::create_unbacked_aliased_2d(
            device, name, width, height, format, usage, mip_levels,
        )?;
        let image = GpuImage::own_2d(
            Arc::clone(device),
            handle,
            extent_2d(width, height),
            format,
            vk::ImageAspectFlags::COLOR,
            mip_levels,
        );
        Ok(Self {
            name,
            image,
            requirements,
            offset: 0,
        })
    }

    /// Default placement aliases byte zero. Concurrent users go after the
    /// previous image, aligned to the requirements of the new image.
    pub fn after(mut self, previous: &Self) -> Self {
        self.offset = previous.range().end;
        self
    }

    pub fn range(&self) -> Range<u64> {
        binding_range(self.requirements, self.offset)
    }

    pub fn bind<const N: usize>(
        name: &str,
        mut targets: [Self; N],
    ) -> Result<(Arc<TransientMemoryHeap>, [GpuImage; N])> {
        let first = targets.first().context("empty transient image group")?;
        let device = &first.image.device;
        ensure!(
            targets.iter().all(|t| Arc::ptr_eq(device, &t.image.device)),
            "mixed devices in transient heap '{name}'"
        );
        let bindings = targets
            .each_ref()
            .map(|t| (t.image.handle, t.requirements, t.offset));
        let heap =
            TransientMemoryHeap::allocate_and_bind_images(Arc::clone(device), name, &bindings)?;
        for target in &mut targets {
            let img = &mut target.image;
            img.transient_heap = Some(Arc::clone(&heap));
            img.view = create_view(
                &img.device,
                img.handle,
                img.format,
                img.aspect,
                0,
                img.mip_levels,
            )
            .with_context(|| format!("create aliased VkImageView '{}'", target.name))?;
        }
        Ok((heap, targets.map(|t| t.image)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_targets_align_to_the_next_image_and_later_aliases_restart_at_zero() {
        let range = |size, alignment, offset| {
            binding_range(
                vk::MemoryRequirements {
                    size,
                    alignment,
                    memory_type_bits: 1,
                },
                offset,
            )
        };
        let mask = range(96, 32, 0);
        let raw = range(64, 128, mask.end);
        let filtered = range(64, 64, raw.end);
        let resolved = range(256, 128, 0);
        assert_eq!(mask, 0..96);
        assert_eq!(raw, 128..192);
        assert_eq!(filtered, 192..256);
        assert_eq!(resolved, 0..256);
    }
}
