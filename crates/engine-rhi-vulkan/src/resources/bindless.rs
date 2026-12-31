use crate::convert::{
    from_vk_descriptor_set, from_vk_pipeline_layout, vk_image_layout, vk_image_view,
};
use crate::device::VulkanDevice;
use anyhow::Result;
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::{DescriptorSetHandle, ImageLayout, ImageViewHandle, PipelineLayoutHandle};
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

impl DescriptorSlots {
    fn new(binding: u32, capacity: u32) -> Self {
        Self {
            binding,
            capacity,
            state: Mutex::new(SlotState::default()),
        }
    }

    fn alloc(&self, kind: &str) -> u32 {
        let mut state = self.state.lock().unwrap();
        if let Some(reused) = state.free.pop() {
            state.active[reused as usize] = true;
            return reused;
        }
        let slot = state.active.len() as u32;
        if slot >= self.capacity {
            drop(state);
            panic!("Bindless {kind} heap full");
        }
        state.active.push(true);
        slot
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

fn create_builtin_samplers(device: &ash::Device) -> Result<[vk::Sampler; 4]> {
    Ok([
        // Slot 0: Linear + Repeat + 8x Anisotropy
        create_sampler(
            device,
            vk::Filter::LINEAR,
            vk::SamplerMipmapMode::LINEAR,
            vk::SamplerAddressMode::REPEAT,
            Some(8.0),
            vk::LOD_CLAMP_NONE,
        )?,
        // Slot 1: Nearest + ClampToEdge
        create_sampler(
            device,
            vk::Filter::NEAREST,
            vk::SamplerMipmapMode::NEAREST,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            None,
            0.0,
        )?,
        // Slot 2: Linear + ClampToEdge + 8x Anisotropy for bordered SVT Physical Tile Atlases
        create_sampler(
            device,
            vk::Filter::LINEAR,
            vk::SamplerMipmapMode::LINEAR,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            Some(8.0),
            vk::LOD_CLAMP_NONE,
        )?,
        // Slot 3: Linear + ClampToEdge
        create_sampler(
            device,
            vk::Filter::LINEAR,
            vk::SamplerMipmapMode::LINEAR,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            None,
            vk::LOD_CLAMP_NONE,
        )?,
    ])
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
        let vk_set = unsafe { device.device.allocate_descriptor_sets(&alloc_info) }?[0];

        let pc_range = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::ALL,
            offset: 0,
            size: Self::PUSH_CONSTANT_BYTES,
        }];
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&layouts)
            .push_constant_ranges(&pc_range);
        let vk_pipeline_layout = unsafe { device.device.create_pipeline_layout(&pl_info, None) }?;

        let samplers = create_builtin_samplers(&device.device)?;
        let sampler_infos =
            samplers.map(|sampler| vk::DescriptorImageInfo::default().sampler(sampler));
        let sampler_write = [vk::WriteDescriptorSet::default()
            .dst_set(vk_set)
            .dst_binding(2)
            .dst_array_element(0)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .image_info(&sampler_infos)];
        unsafe { device.device.update_descriptor_sets(&sampler_write, &[]) };

        Ok(Arc::new(Self {
            device,
            pool,
            set_layout,
            vk_set,
            vk_pipeline_layout,
            set: from_vk_descriptor_set(vk_set),
            pipeline_layout: from_vk_pipeline_layout(vk_pipeline_layout),
            samplers,
            sampled: DescriptorSlots::new(0, Self::MAX_SAMPLED_IMAGES),
            storage: DescriptorSlots::new(1, Self::MAX_STORAGE_IMAGES),
        }))
    }

    pub fn register_sampled_image(&self, view: ImageViewHandle, layout: ImageLayout) -> u32 {
        let slot = self.sampled.alloc("sampled image");
        self.device.validation.binding(self.set, 0, slot, view);
        self.write_image_descriptor(
            0,
            slot,
            vk::DescriptorType::SAMPLED_IMAGE,
            view,
            vk_image_layout(layout),
        );
        slot
    }

    /// Schedule a sampled bindless slot for reuse once the GPU reaches `retire_timeline`.
    pub fn retire_sampled_image(&self, slot: u32, retire_timeline: u64) {
        self.sampled
            .retire(&self.device, self.set, slot, retire_timeline);
    }

    pub fn register_storage_image(&self, view: ImageViewHandle) -> u32 {
        let slot = self.storage.alloc("storage image");
        self.device.validation.binding(self.set, 1, slot, view);
        self.write_image_descriptor(
            1,
            slot,
            vk::DescriptorType::STORAGE_IMAGE,
            view,
            vk::ImageLayout::GENERAL,
        );
        slot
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
        self.device.release_heap(self.set);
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
