use crate::convert::{
    from_vk_image, from_vk_image_view, vk_extent3d, vk_format, vk_image, vk_image_aspect,
    vk_image_usage, vk_image_view,
};
use crate::device::VulkanDevice;
use crate::{MemoryClass, MemoryLocation, memory::DeviceAllocation};
use anyhow::{Context, Result, ensure};
use ash::vk;
use engine_rhi::{Extent3D, Format, ImageAspect, ImageHandle, ImageUsage, ImageViewHandle};
use std::{ops::Range, sync::Arc};

/// One device allocation shared by images or buffers with compatible memory requirements.
pub struct TransientMemoryHeap {
    pub(crate) allocation: DeviceAllocation,
    // A cache identity is required even if the optional resource ledger is off.
    heap_id: u64,
    allocated_type_bit: u32,
    pub size_bytes: u64,
    /// Original candidates. Reuse decisions must check the allocated type via `supports_binding`.
    pub memory_type_bits: u32,
    pub linear: bool,
}

impl TransientMemoryHeap {
    /// Allocate a standalone pooled physical heap that can host multiple Placed images/buffers
    /// across frames or topology re-packs without reallocating `VkDeviceMemory`.
    pub fn allocate_raw(
        device: &Arc<VulkanDevice>,
        name: &str,
        size_bytes: u64,
        alignment: u64,
        memory_type_bits: u32,
        linear: bool,
    ) -> Result<Arc<Self>> {
        ensure!(
            memory_type_bits != 0 && size_bytes > 0,
            "TransientMemoryHeap '{name}' requires non-zero size and memory_type_bits"
        );
        let allocated_type_bit = device.memory.transient_type_bit(memory_type_bits);
        let heap_reqs = vk::MemoryRequirements {
            size: size_bytes,
            alignment: alignment.max(1),
            memory_type_bits: allocated_type_bit,
        };
        let allocation = device.allocate(
            MemoryClass::Transient,
            name,
            heap_reqs,
            MemoryLocation::GpuOnly,
            linear,
        )?;
        static NEXT_HEAP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        use std::sync::atomic::Ordering::Relaxed;
        let heap_id = NEXT_HEAP_ID
            .try_update(Relaxed, Relaxed, |id| id.checked_add(1))
            .map_err(|_| anyhow::anyhow!("transient heap IDs exhausted"))?;
        Ok(Arc::new(Self {
            allocation,
            heap_id,
            allocated_type_bit,
            size_bytes,
            memory_type_bits,
            linear,
        }))
    }

    /// Stable per physical heap; independent of validation and aliases.
    pub fn allocation_id(&self) -> u64 {
        self.heap_id
    }

    /// A repack can change the allowed types and require a stricter base alignment.
    pub fn supports_binding(&self, alignment: u64, memory_type_bits: u32) -> bool {
        (self.allocated_type_bit & memory_type_bits) != 0
            && self
                .allocation
                .raw()
                .offset()
                .is_multiple_of(alignment.max(1))
    }

    /// Invalid placements have no representable byte interval. Keep the public
    /// range query infallible and reject the empty result before Vulkan binding.
    pub(super) fn placement(reqs: vk::MemoryRequirements, earliest: u64) -> Range<u64> {
        earliest
            .checked_next_multiple_of(reqs.alignment.max(1))
            .and_then(|start| start.checked_add(reqs.size).map(|end| start..end))
            .unwrap_or(u64::MAX..u64::MAX)
    }

    pub(super) fn validate_placement(
        &self,
        device: &Arc<VulkanDevice>,
        name: &str,
        reqs: vk::MemoryRequirements,
        range: &Range<u64>,
        linear: bool,
    ) -> Result<()> {
        ensure!(
            self.allocation.belongs_to(device) && self.linear == linear,
            "transient '{name}' requires a heap on the same device with linear={linear}"
        );
        let base = self.allocation.raw().offset();
        ensure!(
            !range.is_empty()
                && range.end <= self.size_bytes
                && base.checked_add(range.end).is_some(),
            "transient '{name}' range {range:?} invalid for heap capacity {} at {base}",
            self.size_bytes
        );
        ensure!(
            self.supports_binding(reqs.alignment, reqs.memory_type_bits),
            "transient '{name}' needs alignment {} and types {:#x}, heap base {base} has type {:#x}",
            reqs.alignment,
            reqs.memory_type_bits,
            self.allocated_type_bit
        );
        Ok(())
    }
}

enum ImageMemory {
    Owned(DeviceAllocation),
    Shared(Arc<TransientMemoryHeap>),
}

impl ImageMemory {
    fn allocation(&self) -> &DeviceAllocation {
        match self {
            Self::Owned(allocation) => allocation,
            Self::Shared(heap) => &heap.allocation,
        }
    }
}

/// Device-local 2D Vulkan image + default view backed by `gpu-allocator` or an aliased `TransientMemoryHeap`.
pub struct GpuImage {
    pub handle: ImageHandle,
    pub view: ImageViewHandle,
    pub format: Format,
    pub extent: Extent3D,
    pub aspect: ImageAspect,
    pub mip_levels: u32,
    // Only an image under construction can be unbound. The backing cannot
    // be detached while another owner can still use this image.
    backing: Option<ImageMemory>,
    pub device: Arc<VulkanDevice>,
}

impl engine_rhi::RhiImage for GpuImage {
    #[inline]
    fn handle(&self) -> ImageHandle {
        self.handle
    }
    #[inline]
    fn view(&self) -> ImageViewHandle {
        self.view
    }
    #[inline]
    fn extent(&self) -> Extent3D {
        self.extent
    }
    #[inline]
    fn format(&self) -> Format {
        self.format
    }
    #[inline]
    fn aspect(&self) -> ImageAspect {
        self.aspect
    }
    #[inline]
    fn mip_levels(&self) -> u32 {
        self.mip_levels
    }
}

fn image_queue_families(device: &VulkanDevice, usage: ImageUsage) -> ([u32; 3], usize) {
    let mut qfams = [0u32; 3];
    let mut len = 0usize;
    qfams[len] = device.queues.graphics;
    len += 1;
    // Allow Async Compute sharing on compute/storage images (keep Depth attachments EXCLUSIVE for Z-compression!)
    if device.queues.has_dedicated_compute
        && device.queues.compute != device.queues.graphics
        && !usage.contains(ImageUsage::DEPTH_STENCIL_ATTACHMENT)
        && usage.intersects(ImageUsage::STORAGE | ImageUsage::SAMPLED)
    {
        qfams[len] = device.queues.compute;
        len += 1;
    }
    if device.queues.transfer != device.queues.graphics
        && device.queues.transfer != device.queues.compute
        && !usage.contains(ImageUsage::DEPTH_STENCIL_ATTACHMENT)
        && usage.intersects(ImageUsage::TRANSFER_DST | ImageUsage::TRANSFER_SRC)
    {
        qfams[len] = device.queues.transfer;
        len += 1;
    }
    (qfams, len)
}

fn extent_2d(width: u32, height: u32) -> Extent3D {
    Extent3D {
        width: width.max(1),
        height: height.max(1),
        depth: 1,
    }
}

fn create_view(
    device: &VulkanDevice,
    image: ImageHandle,
    format: Format,
    aspect: ImageAspect,
    base_mip_level: u32,
    level_count: u32,
) -> Result<ImageViewHandle> {
    let info = vk::ImageViewCreateInfo::default()
        .image(vk_image(image))
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format(format))
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk_image_aspect(aspect),
            base_mip_level,
            level_count,
            base_array_layer: 0,
            layer_count: 1,
        });
    Ok(from_vk_image_view(unsafe {
        device.device.create_image_view(&info, None)
    }?))
}

impl GpuImage {
    fn own_2d(
        device: Arc<VulkanDevice>,
        handle: ImageHandle,
        extent: Extent3D,
        format: Format,
        aspect: ImageAspect,
        mip_levels: u32,
    ) -> Self {
        Self {
            handle,
            view: ImageViewHandle::null(),
            format,
            extent,
            aspect,
            mip_levels: mip_levels.max(1),
            backing: None,
            device,
        }
    }

    fn create_image(
        device: &VulkanDevice,
        name: &str,
        extent: Extent3D,
        format: Format,
        usage: ImageUsage,
        mip_levels: u32,
        flags: vk::ImageCreateFlags,
    ) -> Result<(ImageHandle, vk::MemoryRequirements)> {
        let (qfams, qf_len) = image_queue_families(device, usage);
        let mut info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format(format))
            .extent(vk_extent3d(extent))
            .mip_levels(mip_levels.max(1))
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk_image_usage(usage))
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
        Ok((from_vk_image(handle), reqs))
    }

    fn bind(&mut self, name: &str, backing: ImageMemory, sub_offset: u64, size: u64) -> Result<()> {
        // Keep the allocation alive even when a later bind or view creation fails.
        let allocation_id = backing.allocation().id;
        let raw = self.backing.insert(backing).allocation().raw();
        unsafe {
            self.device
                .device
                .bind_image_memory(
                    vk_image(self.handle),
                    raw.memory(),
                    raw.offset() + sub_offset,
                )
                .with_context(|| format!("bind VkImage '{name}'"))?;
        }
        self.view = create_view(
            &self.device,
            self.handle,
            self.format,
            self.aspect,
            0,
            self.mip_levels,
        )
        .with_context(|| format!("create VkImageView '{name}'"))?;
        self.device
            .validation
            .bind_image(self, name, allocation_id, sub_offset, size);
        Ok(())
    }

    pub fn memory_class(&self) -> MemoryClass {
        self.backing
            .as_ref()
            .expect("bound image")
            .allocation()
            .class()
    }

    pub fn transient_heap(&self) -> Option<&TransientMemoryHeap> {
        match &self.backing {
            Some(ImageMemory::Shared(heap)) => Some(heap),
            _ => None,
        }
    }

    /// Create a single-mip image view for per-subresource sampling/storage (e.g., 6-mip Bloom pyramid).
    pub fn create_mip_view(&self, mip_level: u32) -> Result<ImageViewHandle> {
        ensure!(
            mip_level < self.mip_levels,
            "mip_level {mip_level} out of bounds ({})",
            self.mip_levels
        );
        let view = create_view(
            &self.device,
            self.handle,
            self.format,
            self.aspect,
            mip_level,
            1,
        )
        .with_context(|| format!("create single-mip VkImageView (mip {mip_level})"))?;
        self.device.validation.view(self.handle, view);
        Ok(view)
    }

    /// # Safety
    /// `view` must be a live, unused view returned by this image's `create_mip_view`.
    pub unsafe fn destroy_mip_view(&self, view: ImageViewHandle) {
        self.device.release_view(view);
        unsafe {
            self.device
                .device
                .destroy_image_view(vk_image_view(view), None)
        }
    }

    pub fn new_2d(device: Arc<VulkanDevice>, desc: engine_rhi::RhiImageDesc<'_>) -> Result<Self> {
        let class = MemoryClass::ALL
            .get(desc.memory_class as usize)
            .copied()
            .unwrap_or(MemoryClass::Target);
        let extent = extent_2d(desc.width, desc.height);
        let (handle, reqs) = Self::create_image(
            &device,
            desc.name,
            extent,
            desc.format,
            desc.usage,
            desc.mip_levels,
            vk::ImageCreateFlags::empty(),
        )?;
        let mut image = Self::own_2d(
            Arc::clone(&device),
            handle,
            extent,
            desc.format,
            desc.aspect,
            desc.mip_levels,
        );
        let allocation = device.allocate(class, desc.name, reqs, MemoryLocation::GpuOnly, false)?;
        image.bind(desc.name, ImageMemory::Owned(allocation), 0, reqs.size)?;
        Ok(image)
    }
}

impl Drop for GpuImage {
    fn drop(&mut self) {
        if !self.view.is_null() {
            self.device.release_image(self.handle, self.view);
        }
        unsafe {
            self.device
                .device
                .destroy_image_view(vk_image_view(self.view), None);
            self.device
                .device
                .destroy_image(vk_image(self.handle), None);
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
        format: Format,
        usage: ImageUsage,
        mip_levels: u32,
    ) -> Result<Self> {
        let extent = extent_2d(width, height);
        let (handle, requirements) = GpuImage::create_image(
            device,
            name,
            extent,
            format,
            usage,
            mip_levels,
            vk::ImageCreateFlags::ALIAS,
        )?;
        let image = GpuImage::own_2d(
            Arc::clone(device),
            handle,
            extent,
            format,
            ImageAspect::COLOR,
            mip_levels,
        );
        Ok(Self {
            name,
            image,
            requirements,
            offset: 0,
        })
    }

    /// Explicit byte offset placement for general dynamic RDG lifetime interval packing.
    pub fn at_offset(mut self, offset: u64) -> Self {
        self.offset = offset;
        self
    }

    pub fn size_bytes(&self) -> u64 {
        self.requirements.size
    }

    pub fn alignment_bytes(&self) -> u64 {
        self.requirements.alignment.max(1)
    }

    pub fn memory_type_bits(&self) -> u32 {
        self.requirements.memory_type_bits
    }

    pub fn range(&self) -> Range<u64> {
        TransientMemoryHeap::placement(self.requirements, self.offset)
    }

    /// Place and bind this unbound transient image at its configured offset inside an
    /// existing pooled `TransientMemoryHeap` (UE `FRHITransientHeap` placed resource model).
    pub fn bind_into_heap(mut self, heap: Arc<TransientMemoryHeap>) -> Result<GpuImage> {
        let range = self.range();
        heap.validate_placement(
            &self.image.device,
            self.name,
            self.requirements,
            &range,
            false,
        )?;
        self.image.bind(
            self.name,
            ImageMemory::Shared(heap),
            range.start,
            self.requirements.size,
        )?;
        Ok(self.image)
    }
}
