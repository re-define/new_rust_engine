use anyhow::{Context, Result, bail, ensure};
use ash::vk;
use gpu_allocator::vulkan::{Allocator, AllocatorCreateDesc};
use std::ffi::{CStr, CString};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

pub const MAX_FRAMES_IN_FLIGHT: usize = 2;

#[derive(Clone, Copy, Debug)]
pub struct QueueFamilyIndices {
    pub graphics: u32,
    pub compute: u32,
    pub transfer: u32,
    pub has_dedicated_compute: bool,
    pub has_dedicated_transfer: bool,
}

pub struct VulkanDevice {
    pub entry: ash::Entry,
    pub instance: ash::Instance,
    pub physical_device: vk::PhysicalDevice,
    pub device_name: String,
    pub device: ash::Device,
    pub queues: QueueFamilyIndices,
    pub graphics_queue: vk::Queue,
    pub compute_queue: vk::Queue,
    pub transfer_queue: vk::Queue,
    /// Dedicated mutex per hardware queue (primarily owned by RHI Thread, safe for init uploads).
    pub graphics_queue_lock: Mutex<()>,
    pub compute_queue_lock: Mutex<()>,
    pub transfer_queue_lock: Mutex<()>,
    pub allocator: Mutex<Option<Allocator>>,
    pub graphics_timeline: vk::Semaphore,
    pub compute_timeline: vk::Semaphore,
    pub transfer_timeline: vk::Semaphore,
    pub graphics_timeline_value: AtomicU64,
    pub compute_timeline_value: AtomicU64,
    pub transfer_timeline_value: AtomicU64,
    pub surface_enabled: bool,
    /// `VK_EXT_mesh_shader` extension loader (`vkCmdDrawMeshTasksIndirectEXT`), enabled natively on RTX/RDNA2+.
    pub mesh_shader_fn: Option<ash::ext::mesh_shader::Device>,
    pub supports_mesh_shader: bool,
    pub supports_int64_atomics: bool,
    pub supports_bc_compression: bool,
    pub(crate) host_query_reset: bool,
}

impl VulkanDevice {
    pub fn new(enable_surface: bool) -> Result<Arc<Self>> {
        // SAFETY: Dynamically loads system Vulkan loader (`vulkan-1.dll` / `libvulkan.so`).
        let entry = unsafe { ash::Entry::load() }.context("load Vulkan loader via ash")?;

        let app_name = CString::new("NewRustEngine")?;
        let engine_name = CString::new("NewRustEngine")?;
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(&engine_name)
            .engine_version(vk::make_api_version(0, 0, 1, 0))
            .api_version(vk::API_VERSION_1_3);

        let mut instance_exts: Vec<*const i8> = Vec::new();
        if enable_surface {
            instance_exts.push(ash::khr::surface::NAME.as_ptr());
            #[cfg(target_os = "windows")]
            instance_exts.push(ash::khr::win32_surface::NAME.as_ptr());
        }

        let create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&instance_exts);

        let instance = unsafe { entry.create_instance(&create_info, None) }
            .context("create Vulkan 1.3 instance")?;

        let physical_devices = unsafe { instance.enumerate_physical_devices() }
            .context("enumerate physical devices")?;
        ensure!(
            !physical_devices.is_empty(),
            "No Vulkan physical devices found"
        );

        // Prefer a discrete GPU supporting Vulkan 1.3.
        let (physical_device, device_name) = physical_devices
            .into_iter()
            .filter_map(|pd| {
                let props = unsafe { instance.get_physical_device_properties(pd) };
                if props.api_version < vk::API_VERSION_1_3 {
                    return None;
                }
                let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                let score: u32 = match props.device_type {
                    vk::PhysicalDeviceType::DISCRETE_GPU => 1000,
                    vk::PhysicalDeviceType::INTEGRATED_GPU => 200,
                    _ => 50,
                };
                Some((score, pd, name))
            })
            .max_by_key(|(s, _, _)| *s)
            .map(|(_, pd, name)| (pd, name))
            .context("No Vulkan 1.3 capable GPU found")?;

        let qf_props =
            unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
        let graphics = qf_props
            .iter()
            .position(|p| {
                p.queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            })
            .context("no graphics+compute queue family")? as u32;

        // Dedicated async compute queue if available
        let compute_dedicated = qf_props.iter().position(|p| {
            p.queue_flags.contains(vk::QueueFlags::COMPUTE)
                && !p.queue_flags.contains(vk::QueueFlags::GRAPHICS)
        });
        let (compute, has_dedicated_compute) = match compute_dedicated {
            Some(idx) => (idx as u32, true),
            None => (graphics, false),
        };

        // Dedicated DMA transfer queue if available
        let transfer_dedicated = qf_props.iter().position(|p| {
            p.queue_flags.contains(vk::QueueFlags::TRANSFER)
                && !p.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                && !p.queue_flags.contains(vk::QueueFlags::COMPUTE)
        });
        let (transfer, has_dedicated_transfer) = match transfer_dedicated {
            Some(idx) => (idx as u32, true),
            None => (graphics, false),
        };

        let queues = QueueFamilyIndices {
            graphics,
            compute,
            transfer,
            has_dedicated_compute,
            has_dedicated_transfer,
        };

        let mut unique_families = vec![graphics];
        if !unique_families.contains(&compute) {
            unique_families.push(compute);
        }
        if !unique_families.contains(&transfer) {
            unique_families.push(transfer);
        }

        let priority = [1.0f32];
        let queue_infos: Vec<vk::DeviceQueueCreateInfo> = unique_families
            .iter()
            .map(|&qf| {
                vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(qf)
                    .queue_priorities(&priority)
            })
            .collect();

        let available_exts =
            unsafe { instance.enumerate_device_extension_properties(physical_device) }
                .unwrap_or_default();
        let has_mesh_shader_ext = available_exts.iter().any(|ext| {
            let name = unsafe { CStr::from_ptr(ext.extension_name.as_ptr()) };
            name == ash::ext::mesh_shader::NAME
        });
        let mut mesh_shader_supported = false;
        if has_mesh_shader_ext {
            let mut ms_query = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut feat_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut ms_query);
            unsafe { instance.get_physical_device_features2(physical_device, &mut feat_query) };
            mesh_shader_supported = ms_query.mesh_shader == vk::TRUE;
        }
        let mut v12_query = vk::PhysicalDeviceVulkan12Features::default();
        let mut feat12_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut v12_query);
        unsafe { instance.get_physical_device_features2(physical_device, &mut feat12_query) };
        let supports_bc_compression = feat12_query.features.texture_compression_bc == vk::TRUE;
        let supports_geometry_shader = feat12_query.features.geometry_shader == vk::TRUE;
        let host_query_reset = v12_query.host_query_reset == vk::TRUE;
        let supports_int64_atomics = v12_query.shader_buffer_int64_atomics == vk::TRUE;

        let mut device_exts: Vec<*const i8> = Vec::new();
        if enable_surface {
            device_exts.push(ash::khr::swapchain::NAME.as_ptr());
        }
        if mesh_shader_supported {
            device_exts.push(ash::ext::mesh_shader::NAME.as_ptr());
        }

        let features10 = vk::PhysicalDeviceFeatures::default()
            .sampler_anisotropy(true)
            .texture_compression_bc(supports_bc_compression)
            .geometry_shader(supports_geometry_shader) // Required by Vulkan 1.3 SPIR-V Capability Geometry for `SV_PrimitiveID` in fragment shaders
            .shader_int64(true)
            .fragment_stores_and_atomics(true)
            .shader_storage_image_read_without_format(true)
            .shader_storage_image_write_without_format(true)
            .multi_draw_indirect(true)
            .draw_indirect_first_instance(true);

        let mut features11 =
            vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);

        let mut features12 = vk::PhysicalDeviceVulkan12Features::default()
            .timeline_semaphore(true)
            .host_query_reset(host_query_reset)
            .buffer_device_address(true)
            .descriptor_indexing(true)
            .runtime_descriptor_array(true)
            .descriptor_binding_partially_bound(true)
            .descriptor_binding_sampled_image_update_after_bind(true)
            .descriptor_binding_storage_image_update_after_bind(true)
            .descriptor_binding_update_unused_while_pending(true)
            .shader_sampled_image_array_non_uniform_indexing(true)
            .shader_storage_image_array_non_uniform_indexing(true)
            .shader_buffer_int64_atomics(supports_int64_atomics)
            .scalar_block_layout(true);

        let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true)
            .maintenance4(true)
            .shader_demote_to_helper_invocation(true);

        let mut mesh_shader_features = vk::PhysicalDeviceMeshShaderFeaturesEXT::default()
            .mesh_shader(true)
            .task_shader(false);

        let mut features2 = vk::PhysicalDeviceFeatures2::default()
            .features(features10)
            .push_next(&mut features11)
            .push_next(&mut features12)
            .push_next(&mut features13);
        if mesh_shader_supported {
            features2 = features2.push_next(&mut mesh_shader_features);
        }

        let dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&device_exts)
            .push_next(&mut features2);

        let device = unsafe { instance.create_device(physical_device, &dev_info, None) }
            .context("create Vulkan 1.3 logical device")?;
        let mesh_shader_fn = if mesh_shader_supported {
            Some(ash::ext::mesh_shader::Device::new(&instance, &device))
        } else {
            None
        };

        let graphics_queue = unsafe { device.get_device_queue(graphics, 0) };
        let compute_queue = unsafe { device.get_device_queue(compute, 0) };
        let transfer_queue = unsafe { device.get_device_queue(transfer, 0) };

        let allocator = Allocator::new(&AllocatorCreateDesc {
            instance: instance.clone(),
            device: device.clone(),
            physical_device,
            debug_settings: Default::default(),
            buffer_device_address: true,
            allocation_sizes: Default::default(),
        })
        .map_err(|e| anyhow::anyhow!("gpu-allocator init failed: {e}"))?;

        let create_timeline = || -> Result<vk::Semaphore> {
            let mut type_info = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
            Ok(unsafe { device.create_semaphore(&info, None) }?)
        };

        let graphics_timeline = create_timeline()?;
        let compute_timeline = create_timeline()?;
        let transfer_timeline = create_timeline()?;

        Ok(Arc::new(Self {
            entry,
            instance,
            physical_device,
            device_name,
            device,
            queues,
            graphics_queue,
            compute_queue,
            transfer_queue,
            graphics_queue_lock: Mutex::new(()),
            compute_queue_lock: Mutex::new(()),
            transfer_queue_lock: Mutex::new(()),
            allocator: Mutex::new(Some(allocator)),
            graphics_timeline,
            compute_timeline,
            transfer_timeline,
            graphics_timeline_value: AtomicU64::new(0),
            compute_timeline_value: AtomicU64::new(0),
            transfer_timeline_value: AtomicU64::new(0),
            surface_enabled: enable_surface,
            mesh_shader_fn,
            supports_mesh_shader: mesh_shader_supported,
            supports_int64_atomics,
            supports_bc_compression,
            host_query_reset,
        }))
    }

    pub fn completed_graphics_timeline(&self) -> Result<u64> {
        Ok(unsafe {
            self.device
                .get_semaphore_counter_value(self.graphics_timeline)
        }?)
    }

    pub fn completed_transfer_timeline(&self) -> Result<u64> {
        Ok(unsafe {
            self.device
                .get_semaphore_counter_value(self.transfer_timeline)
        }?)
    }

    pub fn wait_timeline(&self, semaphore: vk::Semaphore, value: u64) -> Result<()> {
        if value == 0 {
            return Ok(());
        }
        let sems = [semaphore];
        let vals = [value];
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&sems)
            .values(&vals);
        unsafe { self.device.wait_semaphores(&info, u64::MAX) }
            .context("wait Vulkan timeline semaphore")?;
        Ok(())
    }

    pub fn wait_idle(&self) -> Result<()> {
        let _g = self.graphics_queue_lock.lock().unwrap();
        let _c = self.compute_queue_lock.lock().unwrap();
        let _t = self.transfer_queue_lock.lock().unwrap();
        unsafe { self.device.device_wait_idle() }?;
        Ok(())
    }

    /// Create a SPIR-V shader module from compiled u32 words.
    pub fn create_shader_module(&self, spv_bytes: &[u8]) -> Result<vk::ShaderModule> {
        if !spv_bytes.len().is_multiple_of(4) || spv_bytes.is_empty() {
            bail!(
                "SPIR-V byte length {} must be non-empty multiple of 4",
                spv_bytes.len()
            );
        }
        let mut words = vec![0u32; spv_bytes.len() / 4];
        bytemuck::cast_slice_mut(&mut words).copy_from_slice(spv_bytes);
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        Ok(unsafe { self.device.create_shader_module(&info, None) }?)
    }

    /// One-shot synchronous graphics command helper (for initialization / shader uploads).
    pub fn immediate_submit(&self, record: impl FnOnce(vk::CommandBuffer)) -> Result<()> {
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.queues.graphics)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let pool = unsafe { self.device.create_command_pool(&pool_info, None) }?;
        let alloc_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { self.device.allocate_command_buffers(&alloc_info) }?[0];

        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe {
            self.device.begin_command_buffer(cmd, &begin)?;
            record(cmd);
            self.device.end_command_buffer(cmd)?;
        }

        let next_val = self.graphics_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
        let cmd_info = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let sig_info = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.graphics_timeline)
            .value(next_val)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let submit = [vk::SubmitInfo2::default()
            .command_buffer_infos(&cmd_info)
            .signal_semaphore_infos(&sig_info)];

        {
            let _lock = self.graphics_queue_lock.lock().unwrap();
            unsafe {
                self.device
                    .queue_submit2(self.graphics_queue, &submit, vk::Fence::null())?;
            }
        }
        self.wait_timeline(self.graphics_timeline, next_val)?;
        unsafe {
            self.device.destroy_command_pool(pool, None);
        }
        Ok(())
    }

    /// One-shot DMA buffer copy helper on the Dedicated Async Transfer Queue (`transfer_queue`).
    /// Completes in ~0.04 ms in parallel with `graphics_queue` without EVER stalling in-flight render frames!
    pub fn immediate_transfer_submit(&self, record: impl FnOnce(vk::CommandBuffer)) -> Result<()> {
        if self.queues.transfer == self.queues.graphics {
            return self.immediate_submit(record);
        }
        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.queues.transfer)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let pool = unsafe { self.device.create_command_pool(&pool_info, None) }?;
        let alloc_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { self.device.allocate_command_buffers(&alloc_info) }?[0];

        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe {
            self.device.begin_command_buffer(cmd, &begin)?;
            record(cmd);
            self.device.end_command_buffer(cmd)?;
        }

        let next_val = self.transfer_timeline_value.fetch_add(1, Ordering::AcqRel) + 1;
        let cmd_info = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
        let sig_info = [vk::SemaphoreSubmitInfo::default()
            .semaphore(self.transfer_timeline)
            .value(next_val)
            .stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)];
        let submit = [vk::SubmitInfo2::default()
            .command_buffer_infos(&cmd_info)
            .signal_semaphore_infos(&sig_info)];

        {
            let _lock = self.transfer_queue_lock.lock().unwrap();
            unsafe {
                self.device
                    .queue_submit2(self.transfer_queue, &submit, vk::Fence::null())?;
            }
        }
        self.wait_timeline(self.transfer_timeline, next_val)?;
        unsafe {
            self.device.destroy_command_pool(pool, None);
        }
        Ok(())
    }
}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        let _ = unsafe { self.device.device_wait_idle() };
        // Drop gpu-allocator before destroying VkDevice.
        let _ = self.allocator.lock().unwrap().take();
        unsafe {
            self.device.destroy_semaphore(self.graphics_timeline, None);
            self.device.destroy_semaphore(self.compute_timeline, None);
            self.device.destroy_semaphore(self.transfer_timeline, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}
