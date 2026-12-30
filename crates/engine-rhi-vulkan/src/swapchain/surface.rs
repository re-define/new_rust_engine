//! Cross-platform `VkSurfaceKHR` creation and surface format / present-mode / scaling selection.

use crate::convert::{vk_color_space, vk_format, vk_present_mode};
use crate::device::VulkanDevice;
use anyhow::{Context, Result, bail};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::SwapchainConfig;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

pub(super) struct SurfaceCaps {
    pub caps: vk::SurfaceCapabilitiesKHR,
    pub present_id2: bool,
    pub present_wait2: bool,
}

pub(super) fn create_platform_surface(
    device: &VulkanDevice,
    window_handle: RawWindowHandle,
    display_handle: RawDisplayHandle,
) -> Result<vk::SurfaceKHR> {
    match (window_handle, display_handle) {
        #[cfg(target_os = "windows")]
        (RawWindowHandle::Win32(win32), _) => {
            let win32_loader =
                ash::khr::win32_surface::Instance::load(&device.entry, &device.instance);
            let hinstance = win32.hinstance.map(|h| h.get()).unwrap_or(0);
            let info = vk::Win32SurfaceCreateInfoKHR::default()
                .hwnd(win32.hwnd.get())
                .hinstance(hinstance);
            unsafe { win32_loader.create_win32_surface(&info, None) }
                .context("create Win32 VkSurfaceKHR")
        }
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        (RawWindowHandle::Wayland(win), RawDisplayHandle::Wayland(disp)) => {
            let loader = ash::khr::wayland_surface::Instance::load(&device.entry, &device.instance);
            let info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(disp.display.as_ptr())
                .surface(win.surface.as_ptr());
            unsafe { loader.create_wayland_surface(&info, None) }
                .context("create Wayland VkSurfaceKHR")
        }
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        (RawWindowHandle::Xcb(win), RawDisplayHandle::Xcb(disp)) => {
            let loader = ash::khr::xcb_surface::Instance::load(&device.entry, &device.instance);
            let connection = disp
                .connection
                .map(|c| c.as_ptr())
                .unwrap_or(std::ptr::null_mut());
            let info = vk::XcbSurfaceCreateInfoKHR::default()
                .connection(connection)
                .window(win.window.get());
            unsafe { loader.create_xcb_surface(&info, None) }.context("create XCB VkSurfaceKHR")
        }
        #[cfg(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        (RawWindowHandle::Xlib(win), RawDisplayHandle::Xlib(disp)) => {
            let loader = ash::khr::xlib_surface::Instance::load(&device.entry, &device.instance);
            let dpy = disp
                .display
                .map(|d| d.as_ptr())
                .unwrap_or(std::ptr::null_mut());
            let info = vk::XlibSurfaceCreateInfoKHR::default()
                .dpy(dpy)
                .window(win.window);
            unsafe { loader.create_xlib_surface(&info, None) }.context("create Xlib VkSurfaceKHR")
        }
        #[cfg(target_os = "macos")]
        (RawWindowHandle::AppKit(win), _) => {
            let loader = ash::ext::metal_surface::Instance::load(&device.entry, &device.instance);
            let info = vk::MetalSurfaceCreateInfoEXT::default().layer(win.ns_view.as_ptr().cast());
            unsafe { loader.create_metal_surface(&info, None) }.context("create Metal VkSurfaceKHR")
        }
        (window, display) => {
            bail!("Unsupported platform surface handle pair: {window:?} / {display:?}")
        }
    }
}

pub(super) fn choose_composite_alpha(
    supported: vk::CompositeAlphaFlagsKHR,
) -> vk::CompositeAlphaFlagsKHR {
    for candidate in [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::INHERIT,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
    ] {
        if supported.contains(candidate) {
            return candidate;
        }
    }
    vk::CompositeAlphaFlagsKHR::OPAQUE
}

fn first_gravity_bit(flags: vk::PresentGravityFlagsKHR) -> Option<vk::PresentGravityFlagsKHR> {
    [
        vk::PresentGravityFlagsKHR::MIN,
        vk::PresentGravityFlagsKHR::CENTERED,
        vk::PresentGravityFlagsKHR::MAX,
    ]
    .into_iter()
    .find(|&candidate| flags.contains(candidate))
}

pub(super) fn choose_format(
    config: &SwapchainConfig,
    formats: &[vk::SurfaceFormatKHR],
) -> vk::SurfaceFormatKHR {
    let preferred_fmt = vk_format(config.preferred_format);
    let preferred_cs = vk_color_space(config.preferred_color_space);
    if let Some(exact) = formats
        .iter()
        .copied()
        .find(|f| f.format == preferred_fmt && f.color_space == preferred_cs)
    {
        return exact;
    }
    if config.hdr {
        if let Some(hdr10) = formats.iter().copied().find(|f| {
            f.format == vk::Format::A2B10G10R10_UNORM_PACK32
                && f.color_space == vk::ColorSpaceKHR::HDR10_ST2084_EXT
        }) {
            return hdr10;
        }
        if let Some(scrgb) = formats.iter().copied().find(|f| {
            f.format == vk::Format::R16G16B16A16_SFLOAT
                && f.color_space == vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT
        }) {
            return scrgb;
        }
    }
    formats
        .iter()
        .copied()
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_UNORM
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        .unwrap_or(formats[0])
}

pub(super) fn choose_present_mode(
    config: &SwapchainConfig,
    supports_fifo_latest_ready: bool,
    modes: &[vk::PresentModeKHR],
) -> vk::PresentModeKHR {
    let preferred = vk_present_mode(config.preferred_present_mode);
    let allow_preferred =
        preferred != vk::PresentModeKHR::FIFO_LATEST_READY || supports_fifo_latest_ready;
    if allow_preferred && modes.contains(&preferred) {
        return preferred;
    }
    if modes.contains(&vk::PresentModeKHR::MAILBOX) {
        vk::PresentModeKHR::MAILBOX
    } else {
        vk::PresentModeKHR::FIFO
    }
}

pub(super) fn choose_scaling_info(
    scaling_caps: Option<vk::SurfacePresentScalingCapabilitiesKHR<'static>>,
    extent: &mut vk::Extent2D,
) -> Option<vk::SwapchainPresentScalingCreateInfoKHR<'static>> {
    let sc = scaling_caps?;
    let behavior = if sc
        .supported_present_scaling
        .contains(vk::PresentScalingFlagsKHR::ONE_TO_ONE)
    {
        vk::PresentScalingFlagsKHR::ONE_TO_ONE
    } else if sc
        .supported_present_scaling
        .contains(vk::PresentScalingFlagsKHR::STRETCH)
    {
        vk::PresentScalingFlagsKHR::STRETCH
    } else {
        return None;
    };
    let gx = first_gravity_bit(sc.supported_present_gravity_x)?;
    let gy = first_gravity_bit(sc.supported_present_gravity_y)?;
    if sc.min_scaled_image_extent.width == 0
        || sc.min_scaled_image_extent.height == 0
        || sc.max_scaled_image_extent.width < sc.min_scaled_image_extent.width
        || sc.max_scaled_image_extent.height < sc.min_scaled_image_extent.height
    {
        return None;
    }
    extent.width = extent.width.clamp(
        sc.min_scaled_image_extent.width,
        sc.max_scaled_image_extent.width,
    );
    extent.height = extent.height.clamp(
        sc.min_scaled_image_extent.height,
        sc.max_scaled_image_extent.height,
    );
    Some(
        vk::SwapchainPresentScalingCreateInfoKHR::default()
            .scaling_behavior(behavior)
            .present_gravity_x(gx)
            .present_gravity_y(gy),
    )
}

pub(super) fn query_surface_caps(
    device: &VulkanDevice,
    surface_loader: &ash::khr::surface::Instance,
    surface_caps2_loader: Option<&ash::khr::get_surface_capabilities2::Instance>,
    surface: vk::SurfaceKHR,
    has_present_wait2: bool,
) -> Result<SurfaceCaps> {
    if let Some(caps2_loader) = surface_caps2_loader {
        let surface_info = vk::PhysicalDeviceSurfaceInfo2KHR::default().surface(surface);
        let mut pid2_caps = vk::SurfaceCapabilitiesPresentId2KHR::default();
        let mut pwait2_caps = vk::SurfaceCapabilitiesPresentWait2KHR::default();
        let caps = {
            let mut caps2 = vk::SurfaceCapabilities2KHR::default();
            if has_present_wait2 {
                caps2 = caps2.push(&mut pid2_caps).push(&mut pwait2_caps);
            }
            unsafe {
                caps2_loader.get_physical_device_surface_capabilities2(
                    device.physical_device,
                    &surface_info,
                    &mut caps2,
                )?;
            }
            caps2.surface_capabilities
        };
        let present_id2 = has_present_wait2 && pid2_caps.present_id2_supported == vk::TRUE;
        let present_wait2 = present_id2 && pwait2_caps.present_wait2_supported == vk::TRUE;
        return Ok(SurfaceCaps {
            caps,
            present_id2,
            present_wait2,
        });
    }
    let caps = unsafe {
        surface_loader.get_physical_device_surface_capabilities(device.physical_device, surface)
    }?;
    Ok(SurfaceCaps {
        caps,
        present_id2: false,
        present_wait2: false,
    })
}

pub(super) fn query_maint1_surface_details(
    device: &VulkanDevice,
    surface_caps2_loader: Option<&ash::khr::get_surface_capabilities2::Instance>,
    surface: vk::SurfaceKHR,
    has_maint1: bool,
    present_mode: vk::PresentModeKHR,
) -> (
    Vec<vk::PresentModeKHR>,
    Option<vk::SurfacePresentScalingCapabilitiesKHR<'static>>,
) {
    let Some(caps2_loader) = surface_caps2_loader.filter(|_| has_maint1) else {
        return (Vec::new(), None);
    };
    let mut mode_info = vk::SurfacePresentModeKHR::default().present_mode(present_mode);
    let surface_info = vk::PhysicalDeviceSurfaceInfo2KHR::default()
        .surface(surface)
        .push(&mut mode_info);

    let mut compat = vk::SurfacePresentModeCompatibilityKHR::default();
    let mut scaling = vk::SurfacePresentScalingCapabilitiesKHR::default();
    {
        let mut caps2 = vk::SurfaceCapabilities2KHR::default()
            .push(&mut compat)
            .push(&mut scaling);
        if unsafe {
            caps2_loader.get_physical_device_surface_capabilities2(
                device.physical_device,
                &surface_info,
                &mut caps2,
            )
        }
        .is_err()
        {
            return (Vec::new(), None);
        }
    }

    let mut modes = Vec::new();
    if compat.present_mode_count > 0 {
        modes.resize(compat.present_mode_count as usize, present_mode);
        let filled = {
            let mut compat_fill =
                vk::SurfacePresentModeCompatibilityKHR::default().present_modes(&mut modes);
            let mut caps2 = vk::SurfaceCapabilities2KHR::default().push(&mut compat_fill);
            let ok = unsafe {
                caps2_loader.get_physical_device_surface_capabilities2(
                    device.physical_device,
                    &surface_info,
                    &mut caps2,
                )
            }
            .is_ok();
            ok.then_some(compat_fill.present_mode_count as usize)
        };
        if let Some(count) = filled {
            modes.truncate(count);
        } else {
            modes.clear();
        }
    }
    (modes, Some(scaling))
}
