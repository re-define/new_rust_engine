use crate::convert::{
    from_vk_descriptor_set, from_vk_pipeline_layout, vk_image_layout, vk_image_view,
};
use crate::device::VulkanDevice;
use anyhow::{Context, Result, ensure};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::{
    DescriptorSetHandle, ImageLayout, ImageViewHandle, PipelineLayoutHandle, RhiImageBinding,
};
use std::sync::{Arc, Mutex};

struct DescriptorSlots {
    binding: u32,
    capacity: u32,
    state: Mutex<SlotState>,
}

#[derive(Default)]
struct SlotState {
    /// The length is the next fresh index. A retired or reclaimed slot is inactive.
    active: Vec<bool>,
    free: Vec<u32>,
    retired: Vec<(u64, u32)>,
}

impl SlotState {
    /// Retiring slots remain unavailable until completion has been observed.
    fn available(&self, capacity: u32) -> usize {
        capacity as usize - self.active.len() + self.free.len()
    }

    /// The caller reserved the entire batch under this same lock.
    fn alloc(&mut self) -> u32 {
        if let Some(slot) = self.free.pop() {
            self.active[slot as usize] = true;
            slot
        } else {
            let slot = self.active.len() as u32;
            self.active.push(true);
            slot
        }
    }
}

impl DescriptorSlots {
    fn new(binding: u32, capacity: u32) -> Self {
        Self {
            binding,
            capacity,
            state: Mutex::new(SlotState::default()),
        }
    }

    fn retire(
        &self,
        device: &VulkanDevice,
        set: DescriptorSetHandle,
        slot: u32,
        retire_timeline: u64,
    ) {
        if slot >= self.capacity {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if !device
            .validation
            .retire(set, self.binding, slot, retire_timeline)
        {
            return;
        }
        // The optional audit ledger must not be the only owner of this invariant.
        if let Some(active) = state.active.get_mut(slot as usize)
            && *active
        {
            *active = false;
            state.retired.push((retire_timeline, slot));
        } else {
            drop(state);
            eprintln!(
                "Bindless binding {} slot {slot} is inactive at retirement {retire_timeline}",
                self.binding
            );
        }
    }

    fn reclaim(
        &self,
        device: &VulkanDevice,
        set: DescriptorSetHandle,
        completed_timeline: u64,
    ) -> usize {
        let mut state = self.state.lock().unwrap();
        let SlotState { free, retired, .. } = &mut *state;
        let pending = retired.len();
        retired.retain(|&(tl, slot)| {
            if tl <= completed_timeline {
                device
                    .validation
                    .reclaim(set, self.binding, slot, completed_timeline);
                free.push(slot);
                false
            } else {
                true
            }
        });
        pending - retired.len()
    }
}

fn create_sampler(
    device: &ash::Device,
    filter: vk::Filter,
    mipmap: vk::SamplerMipmapMode,
    address: vk::SamplerAddressMode,
    anisotropy: Option<f32>,
    max_lod: f32,
) -> Result<vk::Sampler> {
    let mut info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(mipmap)
        .address_mode_u(address)
        .address_mode_v(address)
        .address_mode_w(address)
        .max_lod(max_lod);
    if let Some(max_aniso) = anisotropy {
        info = info.anisotropy_enable(true).max_anisotropy(max_aniso);
    }
    Ok(unsafe { device.create_sampler(&info, None) }?)
}

fn create_builtin_samplers(device: &ash::Device, samplers: &mut [vk::Sampler; 4]) -> Result<()> {
    use vk::{Filter, SamplerAddressMode as Address, SamplerMipmapMode as Mipmap};
    // Order is the shader ABI. Slot 2 samples the bordered SVT tile atlas.
    let settings = [
        (
            Filter::LINEAR,
            Mipmap::LINEAR,
            Address::REPEAT,
            Some(8.0),
            vk::LOD_CLAMP_NONE,
        ),
        (
            Filter::NEAREST,
            Mipmap::NEAREST,
            Address::CLAMP_TO_EDGE,
            None,
            0.0,
        ),
        (
            Filter::LINEAR,
            Mipmap::LINEAR,
            Address::CLAMP_TO_EDGE,
            Some(8.0),
            vk::LOD_CLAMP_NONE,
        ),
        (
            Filter::LINEAR,
            Mipmap::LINEAR,
            Address::CLAMP_TO_EDGE,
            None,
            vk::LOD_CLAMP_NONE,
        ),
    ];
    for (slot, (filter, mipmap, address, aniso, lod)) in settings.into_iter().enumerate() {
        samplers[slot] = create_sampler(device, filter, mipmap, address, aniso, lod)
            .with_context(|| format!("create bindless sampler {slot}"))?;
    }
    Ok(())
}

/// Global Bindless Descriptor Heap (single long-lived DescriptorSet bound once per pass).
/// - Binding 0: `SAMPLED_IMAGE[4096]`
/// - Binding 1: `STORAGE_IMAGE[1024]`
/// - Binding 2: `SAMPLER[64]`
///
/// All buffers are addressed directly via 64-bit Buffer Device Address (BDA) in push constants.
pub struct BindlessHeap {
    pub device: Arc<VulkanDevice>,
    pool: vk::DescriptorPool,
    set_layout: vk::DescriptorSetLayout,
    pub(crate) vk_set: vk::DescriptorSet,
    pub(crate) vk_pipeline_layout: vk::PipelineLayout,
    pub set: DescriptorSetHandle,
    pub pipeline_layout: PipelineLayoutHandle,
    samplers: [vk::Sampler; 4],
    sampled: DescriptorSlots,
    storage: DescriptorSlots,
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

        let flags = vk::DescriptorBindingFlags::PARTIALLY_BOUND
            | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
            | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING;
        let binding_flags = [flags; 3];
        let mut ext_flags =
            vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
            .bindings(&bindings)
            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
            .push(&mut ext_flags);
        let set_layout = unsafe {
            device
                .device
                .create_descriptor_set_layout(&layout_info, None)
        }
        .context("create bindless descriptor set layout")?;
        // Each native handle goes straight into the final owner. Its destructor
        // also covers a partially populated heap on any later Vulkan failure.
        let mut heap = Self {
            device,
            pool: vk::DescriptorPool::null(),
            set_layout,
            vk_set: vk::DescriptorSet::null(),
            vk_pipeline_layout: vk::PipelineLayout::null(),
            set: DescriptorSetHandle::null(),
            pipeline_layout: PipelineLayoutHandle::null(),
            samplers: [vk::Sampler::null(); 4],
            sampled: DescriptorSlots::new(0, Self::MAX_SAMPLED_IMAGES),
            storage: DescriptorSlots::new(1, Self::MAX_STORAGE_IMAGES),
        };
        let vk_device = &heap.device.device;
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
        heap.pool = unsafe { vk_device.create_descriptor_pool(&pool_info, None) }
            .context("create bindless descriptor pool")?;

        let layouts = [set_layout];
        let alloc_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(heap.pool)
            .set_layouts(&layouts);
        heap.vk_set = unsafe { vk_device.allocate_descriptor_sets(&alloc_info) }
            .context("allocate bindless descriptor set")?[0];
        heap.set = from_vk_descriptor_set(heap.vk_set);

        let pc_range = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::ALL,
            offset: 0,
            size: Self::PUSH_CONSTANT_BYTES,
        }];
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&layouts)
            .push_constant_ranges(&pc_range);
        heap.vk_pipeline_layout = unsafe { vk_device.create_pipeline_layout(&pl_info, None) }
            .context("create bindless pipeline layout")?;
        heap.pipeline_layout = from_vk_pipeline_layout(heap.vk_pipeline_layout);

        create_builtin_samplers(vk_device, &mut heap.samplers)?;
        let sampler_infos = heap
            .samplers
            .map(|sampler| vk::DescriptorImageInfo::default().sampler(sampler));
        let sampler_write = [vk::WriteDescriptorSet::default()
            .dst_set(heap.vk_set)
            .dst_binding(2)
            .dst_array_element(0)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(&sampler_infos)];
        unsafe { vk_device.update_descriptor_sets(&sampler_write, &[]) };

        Ok(Arc::new(heap))
    }

    /// Reserve both bindings together. There are no fallible driver calls
    /// between reservation and publication. Only lock the requested kinds,
    /// always sampled before storage, and never hold a lock over a driver call.
    fn reserve_images(
        &self,
        bindings: &mut [RhiImageBinding],
        sampled_count: usize,
        storage_count: usize,
    ) -> Result<(), (usize, usize)> {
        let mut sampled = (sampled_count > 0).then(|| self.sampled.state.lock().unwrap());
        let mut storage = (storage_count > 0).then(|| self.storage.state.lock().unwrap());
        let sampled_free = sampled
            .as_ref()
            .map_or(0, |s| s.available(self.sampled.capacity));
        let storage_free = storage
            .as_ref()
            .map_or(0, |s| s.available(self.storage.capacity));
        if sampled_count > sampled_free || storage_count > storage_free {
            return Err((sampled_free, storage_free));
        }
        for request in bindings {
            if request.sampled_layout.is_some() {
                request.sampled_slot = sampled.as_mut().unwrap().alloc();
            }
            if request.storage {
                request.storage_slot = storage.as_mut().unwrap().alloc();
            }
        }
        Ok(())
    }

    pub fn register_images(&self, bindings: &mut [RhiImageBinding]) -> Result<()> {
        let mut sampled = 0;
        let mut storage = 0;
        for binding in bindings.iter() {
            ensure!(
                binding.view != ImageViewHandle::null()
                    && (binding.sampled_layout.is_some() || binding.storage)
                    && binding.sampled_slot == u32::MAX
                    && binding.storage_slot == u32::MAX,
                "invalid or already registered bindless image"
            );
            if let Some(layout) = binding.sampled_layout {
                ensure!(
                    matches!(
                        layout,
                        ImageLayout::General
                            | ImageLayout::ShaderReadOnlyOptimal
                            | ImageLayout::DepthReadOnlyOptimal
                            | ImageLayout::DepthStencilReadOnlyOptimal
                    ),
                    "invalid bindless sampled image layout {layout:?}"
                );
                sampled += 1;
            }
            storage += usize::from(binding.storage);
        }
        if self.reserve_images(bindings, sampled, storage).is_err() {
            // A previous submitted frame may have finished since the last
            // reclaim. Never wait for a future or unsubmitted timeline value.
            self.reclaim_completed(self.device.completed_graphics_timeline()?);
            if let Err((s, u)) = self.reserve_images(bindings, sampled, storage) {
                anyhow::bail!(
                    "bindless capacity exhausted: requested {sampled} sampled and {storage} storage, available {s} sampled and {u} storage in requested bindings"
                );
            }
        }
        for binding in bindings {
            if let Some(layout) = binding.sampled_layout {
                self.write_image_descriptor(
                    0,
                    binding.sampled_slot,
                    vk::DescriptorType::SAMPLED_IMAGE,
                    binding.view,
                    vk_image_layout(layout),
                );
            }
            if binding.storage {
                self.write_image_descriptor(
                    1,
                    binding.storage_slot,
                    vk::DescriptorType::STORAGE_IMAGE,
                    binding.view,
                    vk::ImageLayout::GENERAL,
                );
            }
        }
        Ok(())
    }

    pub fn register_sampled_image(
        &self,
        view: ImageViewHandle,
        layout: ImageLayout,
    ) -> Result<u32> {
        let mut binding = RhiImageBinding::sampled(view, layout);
        self.register_images(std::slice::from_mut(&mut binding))?;
        Ok(binding.sampled_slot)
    }

    /// Schedule a sampled bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_sampled_image(&self, slot: u32, retire_timeline: u64) {
        self.sampled
            .retire(&self.device, self.set, slot, retire_timeline);
    }

    /// Schedule a storage bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_storage_image(&self, slot: u32, retire_timeline: u64) {
        self.storage
            .retire(&self.device, self.set, slot, retire_timeline);
    }

    /// Reclaim all retired sampled/storage bindless slots whose timeline has completed on the GPU.
    pub fn reclaim_completed(&self, completed_timeline: u64) -> usize {
        self.sampled
            .reclaim(&self.device, self.set, completed_timeline)
            + self
                .storage
                .reclaim(&self.device, self.set, completed_timeline)
    }

    fn write_image_descriptor(
        &self,
        binding: u32,
        slot: u32,
        ty: vk::DescriptorType,
        view: ImageViewHandle,
        layout: vk::ImageLayout,
    ) {
        self.device
            .validation
            .binding(self.set, binding, slot, view);
        let img = [vk::DescriptorImageInfo::default()
            .image_view(vk_image_view(view))
            .image_layout(layout)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.vk_set)
            .dst_binding(binding)
            .dst_array_element(slot)
            .descriptor_type(ty)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
    }
}

impl Drop for BindlessHeap {
    fn drop(&mut self) {
        if !self.set.is_null() {
            self.device.release_heap(self.set);
        }
        unsafe {
            for sampler in self.samplers {
                self.device.device.destroy_sampler(sampler, None);
            }
            self.device
                .device
                .destroy_pipeline_layout(self.vk_pipeline_layout, None);
            self.device.device.destroy_descriptor_pool(self.pool, None);
            self.device
                .device
                .destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}
