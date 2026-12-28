use crate::convert::{
    from_vk_descriptor_set, from_vk_pipeline_layout, from_vk_sampler, vk_image_layout,
    vk_image_view, vk_sampler,
};
use crate::device::VulkanDevice;
use anyhow::Result;
use ash::vk;
use engine_rhi::{
    DescriptorSetHandle, ImageLayout, ImageViewHandle, PipelineLayoutHandle, SamplerHandle,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};

/// Global Bindless Descriptor Heap (single long-lived DescriptorSet bound once per pass).
/// - Binding 0: `SAMPLED_IMAGE[4096]`
/// - Binding 1: `STORAGE_IMAGE[1024]`
/// - Binding 2: `SAMPLER[64]`
///
/// All buffers are addressed directly via 64-bit Buffer Device Address (BDA) in push constants.
pub struct BindlessHeap {
    pub device: Arc<VulkanDevice>,
    pub(crate) pool: vk::DescriptorPool,
    pub(crate) set_layout: vk::DescriptorSetLayout,
    pub(crate) vk_set: vk::DescriptorSet,
    pub(crate) vk_pipeline_layout: vk::PipelineLayout,
    pub set: DescriptorSetHandle,
    pub pipeline_layout: PipelineLayoutHandle,
    linear_sampler: SamplerHandle,
    nearest_sampler: SamplerHandle,
    linear_clamp_aniso_sampler: SamplerHandle,
    linear_clamp_sampler: SamplerHandle,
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

        let linear_sampler = from_vk_sampler(unsafe {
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
        }?);

        let nearest_sampler = from_vk_sampler(unsafe {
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
        }?);

        // Slot 2: Linear + ClampToEdge + 8× Anisotropy for bordered SVT Physical Tile Atlases!
        let linear_clamp_aniso_sampler = from_vk_sampler(unsafe {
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
        }?);

        let linear_clamp_sampler = from_vk_sampler(unsafe {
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
        }?);

        let heap = Arc::new(Self {
            device,
            pool,
            set_layout,
            vk_set,
            vk_pipeline_layout,
            set: from_vk_descriptor_set(vk_set),
            pipeline_layout: from_vk_pipeline_layout(vk_pipeline_layout),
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

    pub fn register_sampled_image(&self, view: ImageViewHandle, layout: ImageLayout) -> u32 {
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

    fn write_sampled_image(&self, slot: u32, view: ImageViewHandle, layout: ImageLayout) {
        let img = [vk::DescriptorImageInfo::default()
            .image_view(vk_image_view(view))
            .image_layout(vk_image_layout(layout))];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.vk_set)
            .dst_binding(0)
            .dst_array_element(slot)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
    }

    pub fn register_storage_image(&self, view: ImageViewHandle) -> u32 {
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

    fn write_storage_image(&self, slot: u32, view: ImageViewHandle) {
        let img = [vk::DescriptorImageInfo::default()
            .image_view(vk_image_view(view))
            .image_layout(vk::ImageLayout::GENERAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.vk_set)
            .dst_binding(1)
            .dst_array_element(slot)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .image_info(&img)];
        unsafe { self.device.device.update_descriptor_sets(&write, &[]) };
    }

    fn register_sampler(&self, sampler: SamplerHandle) -> u32 {
        let slot = self.next_sampler.fetch_add(1, Ordering::Relaxed);
        assert!(slot < Self::MAX_SAMPLERS, "Bindless sampler heap full");
        let img = [vk::DescriptorImageInfo::default().sampler(vk_sampler(sampler))];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.vk_set)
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
                .destroy_sampler(vk_sampler(self.linear_sampler), None);
            self.device
                .device
                .destroy_sampler(vk_sampler(self.nearest_sampler), None);
            self.device
                .device
                .destroy_sampler(vk_sampler(self.linear_clamp_aniso_sampler), None);
            self.device
                .device
                .destroy_sampler(vk_sampler(self.linear_clamp_sampler), None);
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
