//! Vulkan instance bootstrap, physical device selection, queue family probing, and feature queries.

use super::QueueFamilyIndices;
use anyhow::{Context, Result, ensure};
use ash::vk;
use engine_rhi::ExtensionRequest;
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

pub(super) fn has_extension(available: &[vk::ExtensionProperties], name: &CStr) -> bool {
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
