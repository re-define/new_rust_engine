//! Physical device feature capability probing and Vulkan 1.4/1.3 logical device creation.

use super::ExtensionVariant;
use super::probe::{
    InstanceSurfaceCaps, append_extensions, detect_variant, has_extension, push_variant,
};
use anyhow::{Context, Result};
use ash::vk::{self, Handle, TaggedStructure as _};
use engine_rhi::{ExtensionRequest, NativeDeviceProbe};

pub(super) struct ProbedDeviceCaps {
    pub available_exts: Vec<vk::ExtensionProperties>,
    pub effective_api_version: u32,
    pub maintenance5: bool,
    pub calibrated_timestamps: Option<ExtensionVariant>,
    pub swapchain_maint1: Option<ExtensionVariant>,
    pub present_wait2: bool,
    pub fifo_latest_ready: Option<ExtensionVariant>,
    pub mesh_shader: bool,
    pub task_shader: bool,
    pub bc_compression: bool,
    pub geometry_shader: bool,
    pub host_query_reset: bool,
    pub int64_atomics: bool,
    pub r11g11b10_storage: bool,
    pub max_push_constants_size: u32,
    pub timestamp_period_ns: f32,
}

pub(super) struct LogicalDeviceInit {
    pub device: ash::Device,
    pub khr_rt_enabled: bool,
    pub mega_enabled: bool,
    pub ptlas_enabled: bool,
}

pub(super) fn query_device_caps(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    instance_api_version: u32,
    pd_props: &vk::PhysicalDeviceProperties,
    enable_surface: bool,
    surface_caps: InstanceSurfaceCaps,
) -> Result<ProbedDeviceCaps> {
    let available_exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }
        .context("enumerate Vulkan device extensions")?;
    let effective_api_version = instance_api_version.min(pd_props.api_version);
    let is_vulkan_1_4 = effective_api_version >= vk::API_VERSION_1_4;
    let has_mesh_shader_ext = has_extension(&available_exts, ash::ext::mesh_shader::NAME);
    let has_khr_maintenance5 =
        !is_vulkan_1_4 && has_extension(&available_exts, ash::khr::maintenance5::NAME);
    let calibrated_timestamps = detect_variant(
        &available_exts,
        ash::khr::calibrated_timestamps::NAME,
        ash::ext::calibrated_timestamps::NAME,
    );

    let swapchain_maint1_cand = if enable_surface {
        match surface_caps.surface_maint1 {
            Some(ExtensionVariant::Khr)
                if has_extension(&available_exts, ash::khr::swapchain_maintenance1::NAME) =>
            {
                Some(ExtensionVariant::Khr)
            }
            Some(ExtensionVariant::Ext)
                if has_extension(&available_exts, ash::ext::swapchain_maintenance1::NAME) =>
            {
                Some(ExtensionVariant::Ext)
            }
            _ => None,
        }
    } else {
        None
    };
    let present_wait2_cand = enable_surface
        && surface_caps.surface_caps2
        && has_extension(&available_exts, ash::khr::present_id2::NAME)
        && has_extension(&available_exts, ash::khr::present_wait2::NAME);
    let fifo_latest_cand = enable_surface
        .then(|| {
            detect_variant(
                &available_exts,
                ash::khr::present_mode_fifo_latest_ready::NAME,
                ash::ext::present_mode_fifo_latest_ready::NAME,
            )
        })
        .flatten();

    let mut v12_query = vk::PhysicalDeviceVulkan12Features::default();
    let mut ms_query = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
    let mut v14_query = vk::PhysicalDeviceVulkan14Features::default();
    let mut m5_query = vk::PhysicalDeviceMaintenance5Features::default();
    let mut sc_maint1_query = vk::PhysicalDeviceSwapchainMaintenance1FeaturesKHR::default();
    let mut pid2_query = vk::PhysicalDevicePresentId2FeaturesKHR::default();
    let mut pwait2_query = vk::PhysicalDevicePresentWait2FeaturesKHR::default();
    let mut fifo_lr_query = vk::PhysicalDevicePresentModeFifoLatestReadyFeaturesKHR::default();

    let features10 = {
        let mut feat_query = vk::PhysicalDeviceFeatures2::default().push(&mut v12_query);
        if has_mesh_shader_ext {
            feat_query = feat_query.push(&mut ms_query);
        }
        if is_vulkan_1_4 {
            feat_query = feat_query.push(&mut v14_query);
        } else if has_khr_maintenance5 {
            feat_query = feat_query.push(&mut m5_query);
        }
        if swapchain_maint1_cand.is_some() {
            feat_query = feat_query.push(&mut sc_maint1_query);
        }
        if present_wait2_cand {
            feat_query = feat_query.push(&mut pid2_query).push(&mut pwait2_query);
        }
        if fifo_latest_cand.is_some() {
            feat_query = feat_query.push(&mut fifo_lr_query);
        }
        unsafe { instance.get_physical_device_features2(physical_device, &mut feat_query) };
        feat_query.features
    };

    let mesh_shader = has_mesh_shader_ext && ms_query.mesh_shader == vk::TRUE;
    let task_shader = mesh_shader && ms_query.task_shader == vk::TRUE;
    let maintenance5 = if is_vulkan_1_4 {
        v14_query.maintenance5 == vk::TRUE
    } else {
        has_khr_maintenance5 && m5_query.maintenance5 == vk::TRUE
    };
    let swapchain_maint1 =
        swapchain_maint1_cand.filter(|_| sc_maint1_query.swapchain_maintenance1 == vk::TRUE);
    let present_wait2 = present_wait2_cand
        && pid2_query.present_id2 == vk::TRUE
        && pwait2_query.present_wait2 == vk::TRUE;
    let fifo_latest_ready =
        fifo_latest_cand.filter(|_| fifo_lr_query.present_mode_fifo_latest_ready == vk::TRUE);
    let bc_compression = features10.texture_compression_bc == vk::TRUE;
    let geometry_shader = features10.geometry_shader == vk::TRUE;
    let host_query_reset = v12_query.host_query_reset == vk::TRUE;
    let int64_atomics = v12_query.shader_buffer_int64_atomics == vk::TRUE;

    let r11_props = unsafe {
        instance.get_physical_device_format_properties(
            physical_device,
            vk::Format::B10G11R11_UFLOAT_PACK32,
        )
    };
    let r11g11b10_storage = r11_props.optimal_tiling_features.contains(
        vk::FormatFeatureFlags::STORAGE_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
    );

    Ok(ProbedDeviceCaps {
        available_exts,
        effective_api_version,
        maintenance5,
        calibrated_timestamps,
        swapchain_maint1,
        present_wait2,
        fifo_latest_ready,
        mesh_shader,
        task_shader,
        bc_compression,
        geometry_shader,
        host_query_reset,
        int64_atomics,
        r11g11b10_storage,
        max_push_constants_size: pd_props.limits.max_push_constants_size,
        timestamp_period_ns: pd_props.limits.timestamp_period,
    })
}

struct ProbedDeviceExtensions {
    names: Vec<*const i8>,
    khr_rt_enabled: bool,
    mega_enabled: bool,
    ptlas_enabled: bool,
}

fn collect_device_extensions(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    caps: &ProbedDeviceCaps,
    enable_surface: bool,
    is_vulkan_1_4: bool,
) -> ProbedDeviceExtensions {
    let available_exts = &caps.available_exts;
    let mut names: Vec<*const i8> = Vec::new();
    if enable_surface {
        names.push(ash::khr::swapchain::NAME.as_ptr());
        push_variant(
            &mut names,
            caps.swapchain_maint1,
            ash::khr::swapchain_maintenance1::NAME,
            ash::ext::swapchain_maintenance1::NAME,
        );
        if caps.present_wait2 {
            names.push(ash::khr::present_id2::NAME.as_ptr());
            names.push(ash::khr::present_wait2::NAME.as_ptr());
        }
        push_variant(
            &mut names,
            caps.fifo_latest_ready,
            ash::khr::present_mode_fifo_latest_ready::NAME,
            ash::ext::present_mode_fifo_latest_ready::NAME,
        );
    }
    if !is_vulkan_1_4 && caps.maintenance5 {
        names.push(ash::khr::maintenance5::NAME.as_ptr());
    }
    push_variant(
        &mut names,
        caps.calibrated_timestamps,
        ash::khr::calibrated_timestamps::NAME,
        ash::ext::calibrated_timestamps::NAME,
    );
    if caps.mesh_shader {
        names.push(ash::ext::mesh_shader::NAME.as_ptr());
    }
    #[cfg(target_os = "macos")]
    {
        const PORTABILITY_SUBSET: &std::ffi::CStr = c"VK_KHR_portability_subset";
        if has_extension(available_exts, PORTABILITY_SUBSET) {
            names.push(PORTABILITY_SUBSET.as_ptr());
        }
    }

    let khr_rt_enabled = crate::ray_tracing::probe_khr_ray_tracing(
        instance,
        physical_device,
        available_exts,
        &mut names,
    );
    let mega_enabled = khr_rt_enabled
        && crate::mega::probe_cluster_acceleration(
            instance,
            physical_device,
            available_exts,
            &mut names,
        );
    let ptlas_enabled = khr_rt_enabled
        && crate::mega::probe_partitioned_acceleration(
            instance,
            physical_device,
            available_exts,
            &mut names,
        );

    ProbedDeviceExtensions {
        names,
        khr_rt_enabled,
        mega_enabled,
        ptlas_enabled,
    }
}

pub(super) fn create_logical_device(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
    unique_families: &[u32],
    caps: &ProbedDeviceCaps,
    enable_surface: bool,
    request: Option<&mut dyn ExtensionRequest>,
) -> Result<LogicalDeviceInit> {
    let priority = [1.0f32];
    let queue_infos: Vec<vk::DeviceQueueCreateInfo> = unique_families
        .iter()
        .map(|&qf| {
            vk::DeviceQueueCreateInfo::default()
                .queue_family_index(qf)
                .queue_priorities(&priority)
        })
        .collect();

    let is_vulkan_1_4 = caps.effective_api_version >= vk::API_VERSION_1_4;
    let ProbedDeviceExtensions {
        names: mut device_exts,
        khr_rt_enabled,
        mega_enabled,
        ptlas_enabled,
    } = collect_device_extensions(
        instance,
        physical_device,
        caps,
        enable_surface,
        is_vulkan_1_4,
    );

    let extra_device = if let Some(req) = request {
        let native_probe = NativeDeviceProbe::Vulkan {
            instance_raw: instance.handle().as_raw(),
            physical_device_raw: physical_device.as_raw(),
        };
        let names = req.device_extensions(native_probe)?;
        append_extensions(&mut device_exts, &names, &caps.available_exts)?;
        names
    } else {
        Vec::new()
    };

    let features10 = vk::PhysicalDeviceFeatures::default()
        .sampler_anisotropy(true)
        .texture_compression_bc(caps.bc_compression)
        .geometry_shader(caps.geometry_shader)
        .shader_int64(true)
        .fragment_stores_and_atomics(true)
        .shader_storage_image_read_without_format(true)
        .shader_storage_image_write_without_format(true)
        .multi_draw_indirect(true)
        .draw_indirect_first_instance(true);

    let mut features2 = vk::PhysicalDeviceFeatures2::default().features(features10);
    let mut features11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
    let mut features12 = vk::PhysicalDeviceVulkan12Features::default()
        .timeline_semaphore(true)
        .host_query_reset(caps.host_query_reset)
        .buffer_device_address(true)
        .descriptor_indexing(true)
        .runtime_descriptor_array(true)
        .descriptor_binding_partially_bound(true)
        .descriptor_binding_sampled_image_update_after_bind(true)
        .descriptor_binding_storage_image_update_after_bind(true)
        .descriptor_binding_update_unused_while_pending(true)
        .shader_sampled_image_array_non_uniform_indexing(true)
        .shader_storage_image_array_non_uniform_indexing(true)
        .shader_buffer_int64_atomics(caps.int64_atomics)
        .scalar_block_layout(true);
    let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
        .dynamic_rendering(true)
        .synchronization2(true)
        .maintenance4(true)
        .shader_demote_to_helper_invocation(true);
    let mut features14 =
        vk::PhysicalDeviceVulkan14Features::default().maintenance5(caps.maintenance5);
    let mut m5_features = vk::PhysicalDeviceMaintenance5Features::default().maintenance5(true);
    let mut sc_maint1_features =
        vk::PhysicalDeviceSwapchainMaintenance1FeaturesKHR::default().swapchain_maintenance1(true);
    let mut pid2_features = vk::PhysicalDevicePresentId2FeaturesKHR::default().present_id2(true);
    let mut pwait2_features =
        vk::PhysicalDevicePresentWait2FeaturesKHR::default().present_wait2(true);
    let mut fifo_lr_features = vk::PhysicalDevicePresentModeFifoLatestReadyFeaturesKHR::default()
        .present_mode_fifo_latest_ready(true);
    let mut mesh_shader_features = vk::PhysicalDeviceMeshShaderFeaturesEXT::default()
        .mesh_shader(true)
        .task_shader(caps.task_shader);
    let mut ray_query = vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true);
    let mut accel =
        vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default().acceleration_structure(true);
    let mut nv_clas = vk::PhysicalDeviceClusterAccelerationStructureFeaturesNV::default()
        .cluster_acceleration_structure(true);
    let mut nv_ptlas = vk::PhysicalDevicePartitionedAccelerationStructureFeaturesNV::default()
        .partitioned_acceleration_structure(true);

    // Push every feature struct directly onto `DeviceCreateInfo` (each has `p_next == null`,
    // satisfying `TaggedStructure::push`'s single-node invariant without `unsafe extend`).
    let mut dev_info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queue_infos)
        .enabled_extension_names(&device_exts)
        .push(&mut features2)
        .push(&mut features11)
        .push(&mut features12)
        .push(&mut features13);
    if is_vulkan_1_4 {
        dev_info = dev_info.push(&mut features14);
    } else if caps.maintenance5 {
        dev_info = dev_info.push(&mut m5_features);
    }
    if caps.swapchain_maint1.is_some() {
        dev_info = dev_info.push(&mut sc_maint1_features);
    }
    if caps.present_wait2 {
        dev_info = dev_info.push(&mut pid2_features).push(&mut pwait2_features);
    }
    if caps.fifo_latest_ready.is_some() {
        dev_info = dev_info.push(&mut fifo_lr_features);
    }
    if caps.mesh_shader {
        dev_info = dev_info.push(&mut mesh_shader_features);
    }
    if khr_rt_enabled {
        dev_info = dev_info.push(&mut ray_query).push(&mut accel);
    }
    if mega_enabled {
        dev_info = dev_info.push(&mut nv_clas);
    }
    if ptlas_enabled {
        dev_info = dev_info.push(&mut nv_ptlas);
    }

    let result = unsafe { instance.create_device(physical_device, &dev_info, None) };
    drop(extra_device);
    let device = result.with_context(|| {
        format!(
            "create Vulkan {}.{} logical device",
            vk::api_version_major(caps.effective_api_version),
            vk::api_version_minor(caps.effective_api_version),
        )
    })?;

    Ok(LogicalDeviceInit {
        device,
        khr_rt_enabled,
        mega_enabled,
        ptlas_enabled,
    })
}
