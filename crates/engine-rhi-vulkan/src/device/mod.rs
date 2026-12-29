mod probe;
mod rhi_adapter;

pub(crate) use probe::has_extension;
pub use rhi_adapter::VulkanRhiDevice;

use crate::commands::VulkanImmediateEncoder;
use crate::memory::DeviceMemory;
use anyhow::{Result, bail};
use ash::vk;
use engine_rhi::{DeviceCapabilities, ExtensionRequest, RayTracingBackend, RayTracingCapabilities};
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

pub(crate) fn create_timeline_semaphore(device: &ash::Device) -> Result<vk::Semaphore> {
    let mut type_info = vk::SemaphoreTypeCreateInfo::default()
        .semaphore_type(vk::SemaphoreType::TIMELINE)
        .initial_value(0);
    let info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
    Ok(unsafe { device.create_semaphore(&info, None) }?)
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
    pub supports_r11g11b10_storage: bool,
    pub max_push_constants_size: u32,
    pub(crate) host_query_reset: bool,
}

impl RayTracingBackend for VulkanDevice {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities {
        let Some(khr) = &self.rt_khr else {
            return RayTracingCapabilities::default();
        };
        RayTracingCapabilities {
            ray_query: true,
            acceleration_structure: true,
            cluster_acceleration: self.mega.is_some(),
            partitioned_acceleration: self.ptlas.is_some(),
            ray_tracing_pipeline: khr.ray_tracing_pipeline,
            invocation_reorder: khr.invocation_reorder,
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
            r11g11b10_storage: self.supports_r11g11b10_storage,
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
        let (entry, instance) = probe::create_instance(enable_surface, request.as_deref_mut())?;
        let (physical_device, device_name) = probe::select_physical_device(&instance)?;
        let (queues, unique_families) = probe::probe_queue_families(&instance, physical_device)?;
        let caps = probe::query_device_caps(&instance, physical_device)?;

        let init = probe::create_logical_device(
            &instance,
            physical_device,
            &unique_families,
            &caps,
            enable_surface,
            request,
        )?;
        let device = init.device;
        let mesh_shader_fn = caps
            .mesh_shader
            .then(|| ash::ext::mesh_shader::Device::new(&instance, &device));

        let graphics_queue = unsafe { device.get_device_queue(queues.graphics, 0) };
        let compute_queue = unsafe { device.get_device_queue(queues.compute, 0) };
        let transfer_queue = unsafe { device.get_device_queue(queues.transfer, 0) };
        let memory = DeviceMemory::new(&instance, &device, physical_device, &caps.available_exts)?;

        let graphics_timeline = create_timeline_semaphore(&device)?;
        let compute_timeline = create_timeline_semaphore(&device)?;
        let transfer_timeline = create_timeline_semaphore(&device)?;

        let rt_khr = init.khr_rt_enabled.then(|| {
            crate::ray_tracing::KhrRayTracingDevice::load(&instance, physical_device, &device)
        });
        let mega = init
            .mega_enabled
            .then(|| crate::mega::MegaDevice::load(&instance, physical_device, &device))
            .transpose()?;
        let ptlas = init
            .ptlas_enabled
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
            supports_mesh_shader: caps.mesh_shader,
            supports_task_shader: caps.task_shader,
            supports_int64_atomics: caps.int64_atomics,
            supports_bc_compression: caps.bc_compression,
            supports_r11g11b10_storage: caps.r11g11b10_storage,
            max_push_constants_size: caps.max_push_constants_size,
            host_query_reset: caps.host_query_reset,
        }))
    }

    pub fn completed_graphics_timeline(&self) -> Result<u64> {
        Ok(unsafe {
            self.device
                .get_semaphore_counter_value(self.graphics_timeline)
        }?)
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
