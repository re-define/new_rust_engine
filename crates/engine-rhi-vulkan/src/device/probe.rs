//! Vulkan instance bootstrap, physical device selection, queue family probing, and feature queries.

use super::QueueFamilyIndices;
use anyhow::{Context, Result, ensure};
use ash::vk::{self, Handle};
use engine_rhi::{ExtensionRequest, NativeDeviceProbe};
use std::ffi::{CStr, CString};
use std::sync::Mutex;

pub(super) struct ProbedDeviceCaps {
    pub available_exts: Vec<vk::ExtensionProperties>,
    pub mesh_shader: bool,
    pub task_shader: bool,
    pub bc_compression: bool,
    pub geometry_shader: bool,
    pub host_query_reset: bool,
    pub int64_atomics: bool,
    pub r11g11b10_storage: bool,
    pub max_push_constants_size: u32,
}

pub(super) struct LogicalDeviceInit {
    pub device: ash::Device,
    pub khr_rt_enabled: bool,
    pub mega_enabled: bool,
    pub ptlas_enabled: bool,
}

pub(crate) fn has_extension(available: &[vk::ExtensionProperties], name: &CStr) -> bool {
    available
        .iter()
        .any(|v| v.extension_name_as_c_str().is_ok_and(|s| s == name))
}

pub(super) fn append_extensions(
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
        if !names
            .iter()
            .any(|n| unsafe { CStr::from_ptr(*n) } == requested.as_c_str())
        {
            names.push(requested.as_ptr());
        }
    }
    Ok(())
}

pub(super) fn create_instance<'a>(
    enable_surface: bool,
    request: Option<&mut (dyn ExtensionRequest + 'a)>,
) -> Result<(ash::Entry, ash::Instance)> {
    // Serialize Vulkan loader initialization & instance extension enumeration across threads
    // (prevents Windows `vulkan-1.dll` implicit-layer `VK_INCOMPLETE` races in parallel tests).
    static LOADER_INIT_LOCK: Mutex<()> = Mutex::new(());
    let _loader_guard = LOADER_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entry = unsafe { ash::Entry::load() }.context("load Vulkan loader via ash")?;
    let available_instance_exts = unsafe { entry.enumerate_instance_extension_properties(None) }
        .context("enumerate Vulkan instance extensions")?;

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
    if let Some(req) = request {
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
    Ok((entry, instance))
}

pub(super) fn select_physical_device(
    instance: &ash::Instance,
) -> Result<(vk::PhysicalDevice, String)> {
    let physical_devices =
        unsafe { instance.enumerate_physical_devices() }.context("enumerate physical devices")?;
    ensure!(
        !physical_devices.is_empty(),
        "No Vulkan physical devices found"
    );

    physical_devices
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
        .context("No Vulkan 1.3 capable GPU found")
}

pub(super) fn probe_queue_families(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<(QueueFamilyIndices, Vec<u32>)> {
    let qf_props = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
    let graphics = qf_props
        .iter()
        .position(|p| {
            p.queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        })
        .context("no graphics+compute queue family")? as u32;

    let compute_dedicated = qf_props.iter().position(|p| {
        p.queue_flags.contains(vk::QueueFlags::COMPUTE)
            && !p.queue_flags.contains(vk::QueueFlags::GRAPHICS)
    });
    let (compute, has_dedicated_compute) = match compute_dedicated {
        Some(idx) => (idx as u32, true),
        None => (graphics, false),
    };

    let transfer_dedicated = qf_props.iter().position(|p| {
        p.queue_flags.contains(vk::QueueFlags::TRANSFER)
            && !p.queue_flags.contains(vk::QueueFlags::GRAPHICS)
            && !p.queue_flags.contains(vk::QueueFlags::COMPUTE)
    });
    let (transfer, has_dedicated_transfer) = match transfer_dedicated {
        Some(idx) => (idx as u32, true),
        None => (graphics, false),
    };

    let mut unique_families = vec![graphics];
    if !unique_families.contains(&compute) {
        unique_families.push(compute);
    }
    if !unique_families.contains(&transfer) {
        unique_families.push(transfer);
    }

    Ok((
        QueueFamilyIndices {
            graphics,
            compute,
            transfer,
            has_dedicated_compute,
            has_dedicated_transfer,
        },
        unique_families,
    ))
}

pub(super) fn query_device_caps(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<ProbedDeviceCaps> {
    let available_exts = unsafe { instance.enumerate_device_extension_properties(physical_device) }
        .context("enumerate Vulkan device extensions")?;
    let has_mesh_shader_ext = has_extension(&available_exts, ash::ext::mesh_shader::NAME);
    let mut mesh_shader = false;
    let mut task_shader = false;
    if has_mesh_shader_ext {
        let mut ms_query = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
        let mut feat_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut ms_query);
        unsafe { instance.get_physical_device_features2(physical_device, &mut feat_query) };
        mesh_shader = ms_query.mesh_shader == vk::TRUE;
        task_shader = mesh_shader && ms_query.task_shader == vk::TRUE;
    }
    let mut v12_query = vk::PhysicalDeviceVulkan12Features::default();
    let mut feat12_query = vk::PhysicalDeviceFeatures2::default().push_next(&mut v12_query);
    unsafe { instance.get_physical_device_features2(physical_device, &mut feat12_query) };
    let bc_compression = feat12_query.features.texture_compression_bc == vk::TRUE;
    let geometry_shader = feat12_query.features.geometry_shader == vk::TRUE;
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
    let max_push_constants_size = unsafe {
        instance
            .get_physical_device_properties(physical_device)
            .limits
            .max_push_constants_size
    };
    Ok(ProbedDeviceCaps {
        available_exts,
        mesh_shader,
        task_shader,
        bc_compression,
        geometry_shader,
        host_query_reset,
        int64_atomics,
        r11g11b10_storage,
        max_push_constants_size,
    })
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

    let available_exts = &caps.available_exts;
    let mut device_exts: Vec<*const i8> = Vec::new();
    if enable_surface {
        device_exts.push(ash::khr::swapchain::NAME.as_ptr());
    }
    if caps.mesh_shader {
        device_exts.push(ash::ext::mesh_shader::NAME.as_ptr());
    }
    #[cfg(target_os = "macos")]
    {
        if has_extension(available_exts, ash::khr::portability_subset::NAME) {
            device_exts.push(ash::khr::portability_subset::NAME.as_ptr());
        }
    }

    let khr_rt_enabled = crate::ray_tracing::probe_khr_ray_tracing(
        instance,
        physical_device,
        available_exts,
        &mut device_exts,
    );
    let mut nv = crate::mega::Features::new();
    let mega_enabled =
        khr_rt_enabled && nv.probe(instance, physical_device, available_exts, &mut device_exts);
    let mut ptlas_feat = crate::mega::PtlasFeatures::new();
    let ptlas_enabled = khr_rt_enabled
        && ptlas_feat.probe(instance, physical_device, available_exts, &mut device_exts);

    let mut ray_query = vk::PhysicalDeviceRayQueryFeaturesKHR::default().ray_query(true);
    let mut accel =
        vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default().acceleration_structure(true);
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

    let mut mesh_shader_features = vk::PhysicalDeviceMeshShaderFeaturesEXT::default()
        .mesh_shader(true)
        .task_shader(caps.task_shader);

    let mut features2 = vk::PhysicalDeviceFeatures2::default()
        .features(features10)
        .push_next(&mut features11)
        .push_next(&mut features12)
        .push_next(&mut features13);
    if caps.mesh_shader {
        features2 = features2.push_next(&mut mesh_shader_features);
    }
    if khr_rt_enabled {
        features2 = features2.push_next(&mut ray_query).push_next(&mut accel);
    }
    if mega_enabled {
        features2 = features2.push_next(&mut nv);
    }
    if ptlas_enabled {
        features2 = features2.push_next(&mut ptlas_feat);
    }

    let extra_device = if let Some(req) = request {
        let native_probe = NativeDeviceProbe::Vulkan {
            instance_raw: instance.handle().as_raw(),
            physical_device_raw: physical_device.as_raw(),
        };
        match req.device_extensions(native_probe).and_then(|names| {
            append_extensions(&mut device_exts, &names, available_exts)?;
            Ok(names)
        }) {
            Ok(names) => names,
            Err(err) => {
                unsafe { instance.destroy_instance(None) };
                return Err(err);
            }
        }
    } else {
        Vec::new()
    };

    let dev_info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queue_infos)
        .enabled_extension_names(&device_exts)
        .push_next(&mut features2);

    let result = unsafe { instance.create_device(physical_device, &dev_info, None) };
    drop(extra_device);
    let device = result
        .inspect_err(|_| unsafe { instance.destroy_instance(None) })
        .context("create Vulkan 1.3 logical device")?;

    Ok(LogicalDeviceInit {
        device,
        khr_rt_enabled,
        mega_enabled,
        ptlas_enabled,
    })
}
