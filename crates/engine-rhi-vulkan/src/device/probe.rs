//! Vulkan instance bootstrap, extension matching, physical device selection, and queue probing.

use super::{ExtensionVariant, QueueFamilyIndices};
use anyhow::{Context, Result, ensure};
use ash::vk;
use engine_rhi::ExtensionRequest;
use std::ffi::{CStr, CString};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct InstanceSurfaceCaps {
    pub surface_caps2: bool,
    pub surface_maint1: Option<ExtensionVariant>,
}

pub(crate) fn has_extension(available: &[vk::ExtensionProperties], name: &CStr) -> bool {
    available
        .iter()
        .any(|v| v.extension_name_as_c_str().is_ok_and(|s| s == name))
}

pub(super) fn detect_variant(
    available: &[vk::ExtensionProperties],
    khr: &CStr,
    ext: &CStr,
) -> Option<ExtensionVariant> {
    if has_extension(available, khr) {
        Some(ExtensionVariant::Khr)
    } else if has_extension(available, ext) {
        Some(ExtensionVariant::Ext)
    } else {
        None
    }
}

pub(super) fn push_variant(
    names: &mut Vec<*const i8>,
    variant: Option<ExtensionVariant>,
    khr: &'static CStr,
    ext: &'static CStr,
) {
    match variant {
        Some(ExtensionVariant::Khr) => names.push(khr.as_ptr()),
        Some(ExtensionVariant::Ext) => names.push(ext.as_ptr()),
        None => {}
    }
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
) -> Result<(ash::Entry, ash::Instance, u32, InstanceSurfaceCaps)> {
    // Serialize Vulkan loader initialization & instance extension enumeration across threads
    // (prevents Windows `vulkan-1.dll` implicit-layer `VK_INCOMPLETE` races in parallel tests).
    static LOADER_INIT_LOCK: Mutex<()> = Mutex::new(());
    let _loader_guard = LOADER_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entry = unsafe { ash::Entry::load() }.context("load Vulkan loader via ash")?;
    let loader_version = unsafe { entry.try_enumerate_instance_version() }
        .context("query Vulkan loader instance version")?
        .unwrap_or(vk::API_VERSION_1_0);
    ensure!(
        loader_version >= vk::API_VERSION_1_3,
        "Vulkan loader {}.{}.{} is below required minimum 1.3",
        vk::api_version_major(loader_version),
        vk::api_version_minor(loader_version),
        vk::api_version_patch(loader_version),
    );
    let instance_api_version = if loader_version >= vk::API_VERSION_1_4 {
        vk::API_VERSION_1_4
    } else {
        vk::API_VERSION_1_3
    };
    let available_instance_exts = unsafe { entry.enumerate_instance_extension_properties(None) }
        .context("enumerate Vulkan instance extensions")?;

    let app_name = CString::new("NewRustEngine")?;
    let engine_name = CString::new("NewRustEngine")?;
    let app_info = vk::ApplicationInfo::default()
        .application_name(&app_name)
        .application_version(vk::make_api_version(0, 0, 1, 0))
        .engine_name(&engine_name)
        .engine_version(vk::make_api_version(0, 0, 1, 0))
        .api_version(instance_api_version);

    let mut instance_exts: Vec<*const i8> = Vec::new();
    let mut surface_caps = InstanceSurfaceCaps::default();

    if enable_surface {
        instance_exts.push(ash::khr::surface::NAME.as_ptr());
        if has_extension(
            &available_instance_exts,
            ash::khr::get_surface_capabilities2::NAME,
        ) {
            instance_exts.push(ash::khr::get_surface_capabilities2::NAME.as_ptr());
            surface_caps.surface_caps2 = true;
            surface_caps.surface_maint1 = detect_variant(
                &available_instance_exts,
                ash::khr::surface_maintenance1::NAME,
                ash::ext::surface_maintenance1::NAME,
            );
            push_variant(
                &mut instance_exts,
                surface_caps.surface_maint1,
                ash::khr::surface_maintenance1::NAME,
                ash::ext::surface_maintenance1::NAME,
            );
        }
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
    let instance_flags = if has_extension(
        &available_instance_exts,
        ash::khr::portability_enumeration::NAME,
    ) {
        instance_exts.push(ash::khr::portability_enumeration::NAME.as_ptr());
        vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR
    } else {
        vk::InstanceCreateFlags::empty()
    };
    #[cfg(not(target_os = "macos"))]
    let instance_flags = vk::InstanceCreateFlags::empty();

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

    let instance = unsafe { entry.create_instance(&create_info, None) }.with_context(|| {
        format!(
            "create Vulkan {}.{} instance",
            vk::api_version_major(instance_api_version),
            vk::api_version_minor(instance_api_version),
        )
    })?;
    Ok((entry, instance, instance_api_version, surface_caps))
}

pub(super) fn select_physical_device(
    instance: &ash::Instance,
) -> Result<(vk::PhysicalDevice, String, vk::PhysicalDeviceProperties)> {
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
            Some((score, pd, name, props))
        })
        .max_by_key(|(s, _, _, _)| *s)
        .map(|(_, pd, name, props)| (pd, name, props))
        .context("No Vulkan 1.3+ capable GPU found")
}

pub(super) fn probe_queue_families(
    instance: &ash::Instance,
    physical_device: vk::PhysicalDevice,
) -> Result<(QueueFamilyIndices, Vec<u32>, [u32; 3])> {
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

    let timestamp_valid_bits = [
        qf_props[graphics as usize].timestamp_valid_bits,
        qf_props[compute as usize].timestamp_valid_bits,
        qf_props[transfer as usize].timestamp_valid_bits,
    ];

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
        timestamp_valid_bits,
    ))
}
