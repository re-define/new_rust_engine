use crate::commands::VulkanImmediateEncoder;
use crate::memory::DeviceMemory;
use anyhow::{Context, Result, bail, ensure};
use ash::vk::{self, Handle};
use engine_rhi::{
    DeviceCapabilities, ExtensionRequest, NativeDeviceProbe, RayTracingBackend,
    RayTracingCapabilities,
};
use std::ffi::{CStr, CString};
use std::sync::{Arc, Mutex, atomic::AtomicU64};

pub const MAX_FRAMES_IN_FLIGHT: usize = 2;

#[derive(Clone, Copy, Debug)]
pub struct QueueFamilyIndices {
    pub graphics: u32,
    pub compute: u32,
    pub transfer: u32,
    pub has_dedicated_compute: bool,
    pub has_dedicated_transfer: bool,
}

pub(crate) fn has_extension(available: &[vk::ExtensionProperties], name: &CStr) -> bool {
    available
        .iter()
        .any(|v| v.extension_name_as_c_str().is_ok_and(|s| s == name))
}

fn append_extensions(
    names: &mut Vec<*const i8>,
    extra: &[CString],
    available: &[vk::ExtensionProperties],
) -> Result<()> {
    for requested in extra {
        ensure!(
            has_extension(available, requested.as_c_str()),
            "Vulkan extension unavailable: {}",
            requested.to_string_lossy()
        );
        // All names come from ash or a CString kept alive through the creation call.
        if !names
            .iter()
            .any(|n| unsafe { CStr::from_ptr(*n) } == requested.as_c_str())
        {
            names.push(requested.as_ptr());
        }
    }
    Ok(())
}

pub struct VulkanDevice {
    pub trace: engine_core::trace::Trace,
    pub validation: crate::ResourceValidation,
    /// Standard vendor-agnostic Vulkan KHR ray tracing (`VK_KHR_acceleration_structure` + `VK_KHR_ray_query`).
    pub(crate) rt_khr: Option<crate::ray_tracing::KhrRayTracingDevice>,
    /// Optional NVIDIA cluster-acceleration extension layered on top of standard KHR ray tracing.
    pub(crate) mega: Option<crate::mega::MegaDevice>,
    /// Optional NVIDIA partitioned top-level acceleration structure (`VK_NV_partitioned_acceleration_structure`).
    pub(crate) ptlas: Option<crate::mega::PtlasDevice>,
    pub(crate) entry: ash::Entry,
    pub(crate) instance: ash::Instance,
    pub(crate) physical_device: vk::PhysicalDevice,
    pub device_name: String,
    pub(crate) device: ash::Device,
    pub queues: QueueFamilyIndices,
    pub(crate) graphics_queue: vk::Queue,
    pub(crate) compute_queue: vk::Queue,
    pub(crate) transfer_queue: vk::Queue,
    /// Dedicated mutex per hardware queue (primarily owned by RHI Thread, safe for init uploads).
    pub(crate) graphics_queue_lock: Mutex<()>,
    pub(crate) compute_queue_lock: Mutex<()>,
    pub(crate) transfer_queue_lock: Mutex<()>,
    pub(crate) memory: DeviceMemory,
    pub(crate) graphics_timeline: vk::Semaphore,
    pub(crate) compute_timeline: vk::Semaphore,
    pub(crate) transfer_timeline: vk::Semaphore,
    pub graphics_timeline_value: AtomicU64,
    pub compute_timeline_value: AtomicU64,
    pub transfer_timeline_value: AtomicU64,
    /// `VK_EXT_mesh_shader` extension loader (`vkCmdDrawMeshTasksIndirectEXT`), enabled natively on RTX/RDNA2+.
    pub(crate) mesh_shader_fn: Option<ash::ext::mesh_shader::Device>,
    pub supports_mesh_shader: bool,
    pub supports_task_shader: bool,
    pub supports_int64_atomics: bool,
    pub supports_bc_compression: bool,
    pub supports_draw_indirect_count: bool,
    pub supports_descriptor_buffer: bool,
    pub supports_shader_object: bool,
    pub supports_r11g11b10_storage: bool,
    pub max_push_constants_size: u32,
    pub(crate) host_query_reset: bool,
}

impl RayTracingBackend for VulkanDevice {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities {
        let Some(khr) = &self.rt_khr else {
            return RayTracingCapabilities::default();
        };
        let (cluster_acceleration, max_cluster_triangles, max_cluster_vertices) = match &self.mega {
            Some(m) => (true, m.max_triangles, m.max_vertices),
            None => (false, 0, 0),
        };
        let (partitioned_acceleration, max_partition_count) = match &self.ptlas {
            Some(p) => (true, p.max_partition_count),
            None => (false, 0),
        };
        RayTracingCapabilities {
            ray_query: true,
            acceleration_structure: true,
            cluster_acceleration,
            partitioned_acceleration,
            ray_tracing_pipeline: khr.ray_tracing_pipeline,
            invocation_reorder: khr.invocation_reorder,
            opacity_micromap: khr.opacity_micromap,
            max_ray_recursion_depth: khr.max_ray_recursion_depth,
            max_cluster_triangles,
            max_cluster_vertices,
            max_partition_count,
        }
    }
}

impl VulkanDevice {
    #[inline]
    pub fn mega_device(&self) -> Option<&crate::mega::MegaDevice> {
        self.mega.as_ref()
    }

    #[inline]
    pub fn ptlas_device(&self) -> Option<&crate::mega::PtlasDevice> {
        self.ptlas.as_ref()
    }

    pub fn capabilities(&self) -> DeviceCapabilities {
        DeviceCapabilities {
            mesh_shader: self.supports_mesh_shader,
            task_shader: self.supports_task_shader,
            int64_atomics: self.supports_int64_atomics,
            bc_compression: self.supports_bc_compression,
            draw_indirect_count: self.supports_draw_indirect_count,
            descriptor_buffer: self.supports_descriptor_buffer,
            shader_object: self.supports_shader_object,
            max_push_constants_size: self.max_push_constants_size,
            ray_tracing: self.ray_tracing_capabilities(),
        }
    }

    pub fn new(enable_surface: bool) -> Result<Arc<Self>> {
        Self::with_diagnostics(enable_surface, Default::default(), Default::default())
    }

    pub fn with_diagnostics(
        enable_surface: bool,
        trace: engine_core::trace::Trace,
        validation: crate::ResourceValidation,
    ) -> Result<Arc<Self>> {
        Self::with_extensions(enable_surface, trace, validation, None)
    }

    pub fn with_extensions(
        enable_surface: bool,
        trace: engine_core::trace::Trace,
        validation: crate::ResourceValidation,
        mut request: Option<&mut dyn ExtensionRequest>,
    ) -> Result<Arc<Self>> {
        // SAFETY: Dynamically loads system Vulkan loader (`vulkan-1.dll` / `libvulkan.so` / `libMoltenVK.dylib`).
        let entry = unsafe { ash::Entry::load() }.context("load Vulkan loader via ash")?;
        let available_instance_exts =
            unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();

        let app_name = CString::new("NewRustEngine")?;
        let engine_name = CString::new("NewRustEngine")?;
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(&engine_name)
            .engine_version(vk::make_api_version(0, 0, 1, 0))
            .api_version(vk::API_VERSION_1_3);

        let mut instance_exts: Vec<*const i8> = Vec::new();
        #[allow(unused_mut)]
        let mut instance_flags = vk::InstanceCreateFlags::empty();

        if enable_surface {
            instance_exts.push(ash::khr::surface::NAME.as_ptr());
            #[cfg(target_os = "windows")]
            instance_exts.push(ash::khr::win32_surface::NAME.as_ptr());

            #[cfg(any(
                target_os = "linux",
                target_os = "freebsd",
                target_os = "dragonfly",
                target_os = "netbsd",
                target_os = "openbsd"
            ))]
            {
                for candidate in [
                    ash::khr::wayland_surface::NAME,
                    ash::khr::xcb_surface::NAME,
                    ash::khr::xlib_surface::NAME,
                ] {
                    if has_extension(&available_instance_exts, candidate) {
                        instance_exts.push(candidate.as_ptr());
                    }
                }
            }

            #[cfg(target_os = "macos")]
            {
                if has_extension(&available_instance_exts, ash::ext::metal_surface::NAME) {
                    instance_exts.push(ash::ext::metal_surface::NAME.as_ptr());
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            if has_extension(
                &available_instance_exts,
                ash::khr::portability_enumeration::NAME,
            ) {
                instance_exts.push(ash::khr::portability_enumeration::NAME.as_ptr());
                instance_flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
            }
        }

        let extra_instance;
        if let Some(req) = request.as_deref_mut() {
            extra_instance = req.instance_extensions()?;
            append_extensions(
                &mut instance_exts,
                &extra_instance,
                &available_instance_exts,
            )?;
        }
        let create_info = vk::InstanceCreateInfo::default()
            .flags(instance_flags)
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
        let has_mesh_shader_ext = has_extension(&available_exts, ash::ext::mesh_shader::NAME);
        let mut mesh_shader_supported = false;
        let mut task_shader_supported = false;
        if has_mesh_shader_ext {
            let mut ms_query = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut feat_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut ms_query);
            unsafe { instance.get_physical_device_features2(physical_device, &mut feat_query) };
            mesh_shader_supported = ms_query.mesh_shader == vk::TRUE;
            task_shader_supported = mesh_shader_supported && ms_query.task_shader == vk::TRUE;
        }
        let mut v12_query = vk::PhysicalDeviceVulkan12Features::default();
        let mut feat12_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut v12_query);
        unsafe { instance.get_physical_device_features2(physical_device, &mut feat12_query) };
        let supports_bc_compression = feat12_query.features.texture_compression_bc == vk::TRUE;
        let supports_geometry_shader = feat12_query.features.geometry_shader == vk::TRUE;
        let host_query_reset = v12_query.host_query_reset == vk::TRUE;
        let supports_int64_atomics = v12_query.shader_buffer_int64_atomics == vk::TRUE;
        let supports_draw_indirect_count = v12_query.draw_indirect_count == vk::TRUE;
        let supports_descriptor_buffer =
            has_extension(&available_exts, c"VK_EXT_descriptor_buffer");
        let supports_shader_object = has_extension(&available_exts, c"VK_EXT_shader_object");
        let r11_props = unsafe {
            instance.get_physical_device_format_properties(
                physical_device,
                vk::Format::B10G11R11_UFLOAT_PACK32,
            )
        };
        let supports_r11g11b10_storage = r11_props.optimal_tiling_features.contains(
            vk::FormatFeatureFlags::STORAGE_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        );
        let max_push_constants_size = unsafe {
            instance
                .get_physical_device_properties(physical_device)
                .limits
                .max_push_constants_size
        };

        let mut device_exts: Vec<*const i8> = Vec::new();
        if enable_surface {
            device_exts.push(ash::khr::swapchain::NAME.as_ptr());
        }
        if mesh_shader_supported {
            device_exts.push(ash::ext::mesh_shader::NAME.as_ptr());
        }
        #[cfg(target_os = "macos")]
        {
            if has_extension(&available_exts, ash::khr::portability_subset::NAME) {
                device_exts.push(ash::khr::portability_subset::NAME.as_ptr());
            }
        }

        // Probe vendor-agnostic KHR ray tracing FIRST, then optional NV CLAS acceleration on top.
        let rt_probe = crate::ray_tracing::KhrRayTracingProbe::probe(
            &instance,
            physical_device,
            &available_exts,
            &mut device_exts,
        );
        let mut nv = crate::mega::Features::new();
        let mega_enabled = rt_probe.khr_rt_enabled
            && nv.probe(
                &instance,
                physical_device,
                &available_exts,
                &mut device_exts,
            );
        let mut ptlas_feat = crate::mega::PtlasFeatures::new();
        let ptlas_enabled = rt_probe.khr_rt_enabled
            && ptlas_feat.probe(
                &instance,
                physical_device,
                &available_exts,
                &mut device_exts,
            );
        let mut ray_query = vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true);
        let mut accel = vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default()
            .acceleration_structure(true);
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
            .draw_indirect_count(supports_draw_indirect_count)
            .scalar_block_layout(true);

        let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            .synchronization2(true)
            .maintenance4(true)
            .shader_demote_to_helper_invocation(true);

        let mut mesh_shader_features = vk::PhysicalDeviceMeshShaderFeaturesEXT::default()
            .mesh_shader(true)
            .task_shader(task_shader_supported);

        let mut features2 = vk::PhysicalDeviceFeatures2::default()
            .features(features10)
            .push_next(&mut features11)
            .push_next(&mut features12)
            .push_next(&mut features13);
        if mesh_shader_supported {
            features2 = features2.push_next(&mut mesh_shader_features);
        }

        if rt_probe.khr_rt_enabled {
            features2 = features2.push_next(&mut ray_query).push_next(&mut accel);
        }
        if mega_enabled {
            features2 = features2.push_next(&mut nv);
        }
        if ptlas_enabled {
            features2 = features2.push_next(&mut ptlas_feat);
        }
        let extra_device;
        if let Some(req) = request {
            let probe = NativeDeviceProbe::Vulkan {
                instance_raw: instance.handle().as_raw(),
                physical_device_raw: physical_device.as_raw(),
            };
            extra_device = match req.device_extensions(probe).and_then(|names| {
                append_extensions(&mut device_exts, &names, &available_exts)?;
                Ok(names)
            }) {
                Ok(names) => names,
                Err(err) => {
                    unsafe { instance.destroy_instance(None) };
                    return Err(err);
                }
            };
        } else {
            extra_device = Vec::new();
        }
        let dev_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&device_exts)
            .push_next(&mut features2);

        let result = unsafe { instance.create_device(physical_device, &dev_info, None) };
        drop(extra_device);
        let device = result
            .inspect_err(|_| unsafe { instance.destroy_instance(None) })
            .context("create Vulkan 1.3 logical device")?;
        let mesh_shader_fn = if mesh_shader_supported {
            Some(ash::ext::mesh_shader::Device::new(&instance, &device))
        } else {
            None
        };

        let graphics_queue = unsafe { device.get_device_queue(graphics, 0) };
        let compute_queue = unsafe { device.get_device_queue(compute, 0) };
        let transfer_queue = unsafe { device.get_device_queue(transfer, 0) };

        let memory = DeviceMemory::new(&instance, &device, physical_device, &available_exts)?;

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

        let rt_khr = rt_probe.khr_rt_enabled.then(|| {
            crate::ray_tracing::KhrRayTracingDevice::load(
                &instance,
                physical_device,
                &device,
                &rt_probe,
            )
        });
        let mega = mega_enabled
            .then(|| crate::mega::MegaDevice::load(&instance, physical_device, &device))
            .transpose()?;
        let ptlas = ptlas_enabled
            .then(|| crate::mega::PtlasDevice::load(&instance, physical_device, &device))
            .transpose()?;
        Ok(Arc::new(Self {
            trace,
            validation,
            rt_khr,
            mega,
            ptlas,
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
            memory,
            graphics_timeline,
            compute_timeline,
            transfer_timeline,
            graphics_timeline_value: AtomicU64::new(0),
            compute_timeline_value: AtomicU64::new(0),
            transfer_timeline_value: AtomicU64::new(0),
            mesh_shader_fn,
            supports_mesh_shader: mesh_shader_supported,
            supports_task_shader: task_shader_supported,
            supports_int64_atomics,
            supports_bc_compression,
            supports_draw_indirect_count,
            supports_descriptor_buffer,
            supports_shader_object,
            supports_r11g11b10_storage,
            max_push_constants_size,
            host_query_reset,
        }))
    }

    pub fn completed_graphics_timeline(&self) -> Result<u64> {
        Ok(unsafe {
            self.device
                .get_semaphore_counter_value(self.graphics_timeline)
        }?)
    }

    pub(crate) fn wait_timeline(&self, semaphore: vk::Semaphore, value: u64) -> Result<()> {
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
    pub(crate) fn create_shader_module(&self, spv_bytes: &[u8]) -> Result<vk::ShaderModule> {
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

    /// Synchronous initialization submission using the backend-agnostic `VulkanImmediateEncoder`.
    /// Must not signal frame timelines because RHI may have reserved earlier values.
    pub fn immediate_submit(&self, record: impl FnOnce(&VulkanImmediateEncoder<'_>)) -> Result<()> {
        self.immediate_submit_raw(|cmd| {
            let encoder = VulkanImmediateEncoder::new(&self.device, cmd);
            record(&encoder);
        })
    }

    /// Synchronous DMA transfer submission using the backend-agnostic `VulkanImmediateEncoder`.
    pub fn immediate_transfer_submit(
        &self,
        record: impl FnOnce(&VulkanImmediateEncoder<'_>),
    ) -> Result<()> {
        self.submit_and_wait(
            self.queues.transfer,
            self.transfer_queue,
            self.transfer_lock(),
            |cmd| {
                let encoder = VulkanImmediateEncoder::new(&self.device, cmd);
                record(&encoder);
            },
        )
    }

    pub(crate) fn immediate_submit_raw(
        &self,
        record: impl FnOnce(vk::CommandBuffer),
    ) -> Result<()> {
        self.submit_and_wait(
            self.queues.graphics,
            self.graphics_queue,
            &self.graphics_queue_lock,
            record,
        )
    }

    pub(crate) fn transfer_lock(&self) -> &Mutex<()> {
        if self.transfer_queue == self.graphics_queue {
            &self.graphics_queue_lock
        } else if self.transfer_queue == self.compute_queue {
            &self.compute_queue_lock
        } else {
            &self.transfer_queue_lock
        }
    }

    fn submit_and_wait(
        &self,
        family: u32,
        queue: vk::Queue,
        lock: &Mutex<()>,
        record: impl FnOnce(vk::CommandBuffer),
    ) -> Result<()> {
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        let pool = unsafe { self.device.create_command_pool(&info, None) }?;
        let result = (|| -> Result<()> {
            let alloc = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            let cmd = unsafe { self.device.allocate_command_buffers(&alloc) }?[0];
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            unsafe { self.device.begin_command_buffer(cmd, &begin)? };
            record(cmd);
            unsafe { self.device.end_command_buffer(cmd)? };
            let commands = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            let submit = [vk::SubmitInfo2::default().command_buffer_infos(&commands)];
            let fence = unsafe {
                self.device
                    .create_fence(&vk::FenceCreateInfo::default(), None)
            }?;
            let submitted = {
                let _queue_guard = lock.lock().unwrap();
                unsafe { self.device.queue_submit2(queue, &submit, fence) }
            };
            let done = submitted
                .and_then(|_| unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) });
            unsafe { self.device.destroy_fence(fence, None) };
            Ok(done?)
        })();
        unsafe { self.device.destroy_command_pool(pool, None) };
        result
    }
}

impl Drop for VulkanDevice {
    fn drop(&mut self) {
        let _ = unsafe { self.device.device_wait_idle() };
        // Drop gpu-allocator before destroying VkDevice.
        self.memory.shutdown();
        unsafe {
            self.device.destroy_semaphore(self.graphics_timeline, None);
            self.device.destroy_semaphore(self.compute_timeline, None);
            self.device.destroy_semaphore(self.transfer_timeline, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// Production Vulkan adapter implementing backend-agnostic [`engine_rhi::RhiDevice`] over
/// [`VulkanDevice`] + [`crate::BindlessHeap`].
pub struct VulkanRhiDevice {
    device: Arc<VulkanDevice>,
    bindless: Arc<crate::BindlessHeap>,
}

impl VulkanRhiDevice {
    pub fn new(device: Arc<VulkanDevice>, bindless: Arc<crate::BindlessHeap>) -> Self {
        Self { device, bindless }
    }
}

impl engine_rhi::RhiDevice for VulkanRhiDevice {
    fn capabilities(&self) -> DeviceCapabilities {
        self.device.capabilities()
    }

    fn create_buffer(
        &self,
        desc: engine_rhi::RhiBufferDesc<'_>,
    ) -> Result<Box<dyn engine_rhi::RhiBuffer>> {
        let class = crate::MemoryClass::ALL
            .get(desc.memory_class as usize)
            .copied()
            .unwrap_or(crate::MemoryClass::Compute);
        let buf = crate::GpuBuffer::new(
            Arc::clone(&self.device),
            class,
            desc.name,
            desc.size,
            desc.usage,
            desc.location,
        )?;
        Ok(Box::new(buf))
    }

    fn create_image_2d(
        &self,
        desc: engine_rhi::RhiImageDesc<'_>,
    ) -> Result<Box<dyn engine_rhi::RhiImage>> {
        let class = crate::MemoryClass::ALL
            .get(desc.memory_class as usize)
            .copied()
            .unwrap_or(crate::MemoryClass::Target);
        let img = crate::GpuImage::new_2d(
            Arc::clone(&self.device),
            class,
            desc.name,
            desc.width,
            desc.height,
            desc.format,
            desc.usage,
            desc.aspect,
            desc.mip_levels,
        )?;
        Ok(Box::new(img))
    }

    fn register_sampled_image(
        &self,
        view: engine_rhi::ImageViewHandle,
        layout: engine_rhi::ImageLayout,
    ) -> u32 {
        self.bindless.register_sampled_image(view, layout)
    }

    fn register_storage_image(&self, view: engine_rhi::ImageViewHandle) -> u32 {
        self.bindless.register_storage_image(view)
    }

    fn immediate_submit(
        &self,
        record: &mut dyn FnMut(&dyn engine_rhi::ImmediateEncoder),
    ) -> Result<()> {
        self.device.immediate_submit(|enc| record(enc))
    }
}
