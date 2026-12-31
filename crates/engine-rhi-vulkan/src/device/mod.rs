mod clock;
mod logical;
mod probe;
mod rhi_adapter;

pub(crate) use clock::{CalibratedTimestamps, ClockAnchor};
pub(crate) use probe::has_extension;
pub use rhi_adapter::VulkanRhiDevice;

use crate::commands::VulkanImmediateEncoder;
use crate::memory::DeviceMemory;
use anyhow::{Result, bail};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::{DeviceCapabilities, ExtensionRequest, RayTracingBackend, RayTracingCapabilities};
use std::borrow::Cow;
use std::sync::{Arc, Mutex, atomic::AtomicU64};

pub const MAX_FRAMES_IN_FLIGHT: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtensionVariant {
    Khr,
    Ext,
}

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
    let info = vk::SemaphoreCreateInfo::default().push(&mut type_info);
    Ok(unsafe { device.create_semaphore(&info, None) }?)
}

/// Decode SPIR-V bytes to 32-bit words with zero copy when 4-byte aligned.
pub(crate) fn spirv_words(spv_bytes: &[u8]) -> Result<Cow<'_, [u32]>> {
    if !spv_bytes.len().is_multiple_of(4) || spv_bytes.is_empty() {
        bail!(
            "SPIR-V byte length {} must be non-empty multiple of 4",
            spv_bytes.len()
        );
    }
    if let Ok(aligned) = bytemuck::try_cast_slice::<u8, u32>(spv_bytes) {
        return Ok(Cow::Borrowed(aligned));
    }
    let mut words = vec![0u32; spv_bytes.len() / 4];
    bytemuck::cast_slice_mut(&mut words).copy_from_slice(spv_bytes);
    Ok(Cow::Owned(words))
}

/// RAII cleanup guard preventing Vulkan handle leaks if any fallible step in
/// `VulkanDevice::with_extensions` fails partway through initialization.
struct DeviceInitGuard {
    instance: Option<ash::Instance>,
    device: Option<ash::Device>,
    memory: Option<DeviceMemory>,
    semaphores: [vk::Semaphore; 3],
    sem_count: usize,
}

impl DeviceInitGuard {
    fn new(instance: ash::Instance) -> Self {
        Self {
            instance: Some(instance),
            device: None,
            memory: None,
            semaphores: [vk::Semaphore::null(); 3],
            sem_count: 0,
        }
    }

    fn instance(&self) -> &ash::Instance {
        self.instance.as_ref().expect("active instance")
    }

    fn device(&self) -> &ash::Device {
        self.device.as_ref().expect("active device")
    }

    fn push_semaphore(&mut self, sem: vk::Semaphore) {
        self.semaphores[self.sem_count] = sem;
        self.sem_count += 1;
    }

    fn into_parts(mut self) -> (ash::Instance, ash::Device, DeviceMemory, [vk::Semaphore; 3]) {
        let instance = self.instance.take().expect("active instance");
        let device = self.device.take().expect("active device");
        let memory = self.memory.take().expect("active memory");
        let sems = self.semaphores;
        self.sem_count = 0;
        (instance, device, memory, sems)
    }
}

impl Drop for DeviceInitGuard {
    fn drop(&mut self) {
        if let Some(mut mem) = self.memory.take() {
            mem.shutdown();
        }
        if let Some(dev) = self.device.take() {
            for &sem in &self.semaphores[..self.sem_count] {
                if sem != vk::Semaphore::null() {
                    unsafe { dev.destroy_semaphore(sem, None) };
                }
            }
            unsafe { dev.destroy_device(None) };
        }
        if let Some(inst) = self.instance.take() {
            unsafe { inst.destroy_instance(None) };
        }
    }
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
    /// Optional `VK_KHR_calibrated_timestamps` / `VK_EXT_calibrated_timestamps` clock calibrator.
    pub(crate) calibrated_timestamps: Option<CalibratedTimestamps>,
    pub(crate) entry: ash::Entry,
    pub(crate) instance: ash::Instance,
    pub(crate) physical_device: vk::PhysicalDevice,
    pub device_name: String,
    /// Negotiated Vulkan API version (`min(instance_api_version, physical_device.api_version)`):
    /// `VK_API_VERSION_1_4` when both loader and GPU support 1.4, otherwise `VK_API_VERSION_1_3`.
    pub api_version: u32,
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
    pub(crate) graphics_timeline_value: AtomicU64,
    pub(crate) compute_timeline_value: AtomicU64,
    pub(crate) transfer_timeline_value: AtomicU64,
    /// `VK_EXT_mesh_shader` extension loader (`vkCmdDrawMeshTasksIndirectEXT`), enabled natively on RTX/RDNA2+.
    pub(crate) mesh_shader_fn: Option<ash::ext::mesh_shader::Device>,
    /// Vulkan 1.4 core `maintenance5` or 1.3 `VK_KHR_maintenance5` (enables inline `ShaderModuleCreateInfo`).
    pub supports_maintenance5: bool,
    pub(crate) surface_caps2_enabled: bool,
    pub(crate) swapchain_maint1_variant: Option<ExtensionVariant>,
    pub(crate) supports_present_wait2: bool,
    pub supports_fifo_latest_ready: bool,
    pub supports_mesh_shader: bool,
    pub supports_task_shader: bool,
    pub supports_int64_atomics: bool,
    pub supports_bc_compression: bool,
    pub supports_r11g11b10_storage: bool,
    pub max_push_constants_size: u32,
    pub(crate) host_query_reset: bool,
    pub(crate) timestamp_period_ns: f32,
    /// Valid timestamp counter bits for `[graphics, compute, transfer]` queue families.
    pub(crate) timestamp_valid_bits: [u32; 3],
}

impl RayTracingBackend for VulkanDevice {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities {
        if self.rt_khr.is_none() {
            return RayTracingCapabilities::default();
        }
        RayTracingCapabilities {
            ray_query: true,
            acceleration_structure: true,
            cluster_acceleration: self.mega.is_some(),
            partitioned_acceleration: self.ptlas.is_some(),
            ray_tracing_pipeline: false,
            invocation_reorder: false,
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
        let (entry, instance, instance_api_version, surface_caps) =
            probe::create_instance(enable_surface, request.as_deref_mut())?;
        let mut guard = DeviceInitGuard::new(instance);

        let (physical_device, device_name, pd_props) =
            probe::select_physical_device(guard.instance())?;
        let (queues, unique_families, timestamp_valid_bits) =
            probe::probe_queue_families(guard.instance(), physical_device)?;
        let caps = logical::query_device_caps(
            guard.instance(),
            physical_device,
            instance_api_version,
            &pd_props,
            enable_surface,
            surface_caps,
        )?;

        let init = logical::create_logical_device(
            guard.instance(),
            physical_device,
            &unique_families,
            &caps,
            enable_surface,
            request,
        )?;
        guard.device = Some(init.device);

        let mesh_shader_fn = caps
            .mesh_shader
            .then(|| ash::ext::mesh_shader::Device::load(guard.instance(), guard.device()));
        let calibrated_timestamps = caps.calibrated_timestamps.and_then(|variant| {
            CalibratedTimestamps::load(
                variant,
                &entry,
                guard.instance(),
                physical_device,
                guard.device(),
            )
        });

        let graphics_queue = unsafe { guard.device().get_device_queue(queues.graphics, 0) };
        let compute_queue = unsafe { guard.device().get_device_queue(queues.compute, 0) };
        let transfer_queue = unsafe { guard.device().get_device_queue(queues.transfer, 0) };

        let memory = DeviceMemory::new(
            guard.instance(),
            guard.device(),
            physical_device,
            &caps.available_exts,
        )?;
        guard.memory = Some(memory);

        for _ in 0..3 {
            let sem = create_timeline_semaphore(guard.device())?;
            guard.push_semaphore(sem);
        }

        let rt_khr = init.khr_rt_enabled.then(|| {
            crate::ray_tracing::KhrRayTracingDevice::load(
                guard.instance(),
                physical_device,
                guard.device(),
            )
        });
        let mega = init.mega_enabled.then(|| {
            crate::mega::MegaDevice::load(guard.instance(), physical_device, guard.device())
        });
        let ptlas = init.ptlas_enabled.then(|| {
            crate::mega::PtlasDevice::load(guard.instance(), physical_device, guard.device())
        });

        let (instance, device, memory, [graphics_timeline, compute_timeline, transfer_timeline]) =
            guard.into_parts();

        Ok(Arc::new(Self {
            trace,
            validation,
            rt_khr,
            mega,
            ptlas,
            calibrated_timestamps,
            entry,
            instance,
            physical_device,
            device_name,
            api_version: caps.effective_api_version,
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
            supports_maintenance5: caps.maintenance5,
            surface_caps2_enabled: surface_caps.surface_caps2,
            swapchain_maint1_variant: caps.swapchain_maint1,
            supports_present_wait2: caps.present_wait2,
            supports_fifo_latest_ready: caps.fifo_latest_ready.is_some(),
            supports_mesh_shader: caps.mesh_shader,
            supports_task_shader: caps.task_shader,
            supports_int64_atomics: caps.int64_atomics,
            supports_bc_compression: caps.bc_compression,
            supports_r11g11b10_storage: caps.r11g11b10_storage,
            max_push_constants_size: caps.max_push_constants_size,
            host_query_reset: caps.host_query_reset,
            timestamp_period_ns: caps.timestamp_period_ns,
            timestamp_valid_bits,
        }))
    }

    /// Last value reserved by the RHI handoff. This may be ahead of the
    /// completed semaphore, but never includes a packet still being recorded.
    pub fn reserved_graphics_timeline(&self) -> u64 {
        self.graphics_timeline_value
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Last value signaled by the physical queue. Only this permits reuse.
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

    /// Create a SPIR-V shader module from compiled u32 words (used on devices without
    /// `maintenance5` and in direct shader tests).
    pub(crate) fn create_shader_module(&self, spv_bytes: &[u8]) -> Result<vk::ShaderModule> {
        let words = spirv_words(spv_bytes)?;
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

    #[cfg(test)]
    pub(crate) fn immediate_transfer_submit(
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
