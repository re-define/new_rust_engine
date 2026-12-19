use crate::convert::{
    from_vk_color_space, from_vk_extent2d, from_vk_format, from_vk_present_mode, vk_color_space,
    vk_format, vk_present_mode,
};
use crate::device::VulkanDevice;
use anyhow::{Context, Result, bail};
use ash::vk;
use engine_rhi::{
    AcquireStatus, Extent2D, Format, PresentMode, SurfaceColorSpace, SwapchainConfig,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::sync::Arc;

/// Vulkan Swapchain owned exclusively by the RHI Thread, created cross-platform
/// from `raw-window-handle` (Win32, Xlib, Xcb, Wayland, AppKit) with configurable HDR/PresentMode.
pub struct VulkanSwapchain {
    device: Arc<VulkanDevice>,
    surface_loader: ash::khr::surface::Instance,
    swapchain_loader: ash::khr::swapchain::Device,
    pub(crate) surface: vk::SurfaceKHR,
    pub(crate) swapchain: vk::SwapchainKHR,
    pub config: SwapchainConfig,
    pub format: Format,
    pub color_space: SurfaceColorSpace,
    pub present_mode: PresentMode,
    pub extent: Extent2D,
    pub(crate) vk_images: Vec<vk::Image>,
}

fn create_platform_surface(
    device: &VulkanDevice,
    window_handle: RawWindowHandle,
    display_handle: RawDisplayHandle,
) -> Result<vk::SurfaceKHR> {
    match (window_handle, display_handle) {
        #[cfg(target_os = "windows")]
        (RawWindowHandle::Win32(win32), _) => {
            let win32_loader =
                ash::khr::win32_surface::Instance::new(&device.entry, &device.instance);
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
            let loader = ash::khr::wayland_surface::Instance::new(&device.entry, &device.instance);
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
            let loader = ash::khr::xcb_surface::Instance::new(&device.entry, &device.instance);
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
            let loader = ash::khr::xlib_surface::Instance::new(&device.entry, &device.instance);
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
            let loader = ash::ext::metal_surface::Instance::new(&device.entry, &device.instance);
            let info = vk::MetalSurfaceCreateInfoEXT::default().layer(win.ns_view.as_ptr().cast());
            unsafe { loader.create_metal_surface(&info, None) }.context("create Metal VkSurfaceKHR")
        }
        (window, display) => {
            bail!("Unsupported platform surface handle pair: {window:?} / {display:?}")
        }
    }
}

impl VulkanSwapchain {
    pub fn new(
        device: Arc<VulkanDevice>,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        extent: [u32; 2],
    ) -> Result<Self> {
        Self::with_config(
            device,
            window_handle,
            display_handle,
            extent,
            SwapchainConfig::default(),
        )
    }

    pub fn with_config(
        device: Arc<VulkanDevice>,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        extent: [u32; 2],
        config: SwapchainConfig,
    ) -> Result<Self> {
        let surface_loader = ash::khr::surface::Instance::new(&device.entry, &device.instance);
        let swapchain_loader = ash::khr::swapchain::Device::new(&device.instance, &device.device);
        let surface = create_platform_surface(&device, window_handle, display_handle)?;

        let mut sc = Self {
            device,
            surface_loader,
            swapchain_loader,
            surface,
            swapchain: vk::SwapchainKHR::null(),
            config,
            format: Format::B8G8R8A8Unorm,
            color_space: SurfaceColorSpace::SrgbNonlinear,
            present_mode: PresentMode::Fifo,
            extent: Extent2D {
                width: extent[0].max(1),
                height: extent[1].max(1),
            },
            vk_images: Vec::new(),
        };
        sc.recreate(extent)?;
        Ok(sc)
    }

    fn choose_format(&self, formats: &[vk::SurfaceFormatKHR]) -> vk::SurfaceFormatKHR {
        let preferred_fmt = vk_format(self.config.preferred_format);
        let preferred_cs = vk_color_space(self.config.preferred_color_space);
        if let Some(exact) = formats
            .iter()
            .copied()
            .find(|f| f.format == preferred_fmt && f.color_space == preferred_cs)
        {
            return exact;
        }
        if self.config.hdr {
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

    fn choose_present_mode(&self, modes: &[vk::PresentModeKHR]) -> vk::PresentModeKHR {
        let preferred = vk_present_mode(self.config.preferred_present_mode);
        if modes.contains(&preferred) {
            return preferred;
        }
        if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        }
    }

    fn try_create_swapchain(
        &mut self,
        desired_extent: [u32; 2],
        old: vk::SwapchainKHR,
    ) -> Result<
        Option<(
            vk::SwapchainKHR,
            vk::SurfaceFormatKHR,
            vk::PresentModeKHR,
            vk::Extent2D,
        )>,
    > {
        let caps = unsafe {
            self.surface_loader
                .get_physical_device_surface_capabilities(self.device.physical_device, self.surface)
        }?;
        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: desired_extent[0]
                    .max(1)
                    .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: desired_extent[1]
                    .max(1)
                    .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        if extent.width == 0 || extent.height == 0 {
            return Ok(None);
        }

        let formats = unsafe {
            self.surface_loader
                .get_physical_device_surface_formats(self.device.physical_device, self.surface)
        }?;
        let chosen = self.choose_format(&formats);

        let mut image_count = (caps.min_image_count + 1).max(3);
        if caps.max_image_count > 0 {
            image_count = image_count.min(caps.max_image_count);
        }

        let present_modes = unsafe {
            self.surface_loader
                .get_physical_device_surface_present_modes(
                    self.device.physical_device,
                    self.surface,
                )
        }?;
        let present_mode = self.choose_present_mode(&present_modes);

        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(chosen.format)
            .image_color_space(chosen.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old);

        let swapchain = unsafe { self.swapchain_loader.create_swapchain(&info, None) }
            .context("create VkSwapchainKHR")?;
        Ok(Some((swapchain, chosen, present_mode, extent)))
    }

    pub fn recreate(&mut self, desired_extent: [u32; 2]) -> Result<bool> {
        let caps = unsafe {
            self.surface_loader
                .get_physical_device_surface_capabilities(self.device.physical_device, self.surface)
        }?;
        if caps.current_extent.width == 0 || caps.current_extent.height == 0 {
            return Ok(false);
        }

        let _ = self.device.wait_idle();
        self.vk_images.clear();

        let old = self.swapchain;
        // Take ownership of `old` before creation: Vulkan retires `old` even if create_swapchain fails
        // mid-drag during a live resize!
        self.swapchain = vk::SwapchainKHR::null();

        let created = match self.try_create_swapchain(desired_extent, old) {
            Ok(Some(res)) => {
                if old != vk::SwapchainKHR::null() {
                    unsafe { self.swapchain_loader.destroy_swapchain(old, None) };
                }
                Some(res)
            }
            Ok(None) => {
                if old != vk::SwapchainKHR::null() {
                    unsafe { self.swapchain_loader.destroy_swapchain(old, None) };
                }
                None
            }
            Err(_) => {
                // `old` is now retired; destroy it cleanly and retry once with fresh surface caps
                if old != vk::SwapchainKHR::null() {
                    unsafe { self.swapchain_loader.destroy_swapchain(old, None) };
                }
                self.try_create_swapchain(desired_extent, vk::SwapchainKHR::null())?
            }
        };

        let Some((swapchain, chosen, present_mode, extent)) = created else {
            return Ok(false);
        };

        let vk_images = unsafe { self.swapchain_loader.get_swapchain_images(swapchain) }?;

        self.swapchain = swapchain;
        self.format = from_vk_format(chosen.format);
        self.color_space = from_vk_color_space(chosen.color_space);
        self.present_mode = from_vk_present_mode(present_mode);
        self.extent = from_vk_extent2d(extent);
        self.vk_images = vk_images;
        Ok(true)
    }

    pub(crate) fn acquire_next_image(&self, signal_sem: vk::Semaphore) -> AcquireStatus {
        if self.swapchain == vk::SwapchainKHR::null() {
            return AcquireStatus::OutOfDate;
        }
        // Bounded 100 ms timeout prevents live resize deadlocks on the RHI thread.
        match unsafe {
            self.swapchain_loader.acquire_next_image(
                self.swapchain,
                100_000_000,
                signal_sem,
                vk::Fence::null(),
            )
        } {
            Ok((index, suboptimal)) => AcquireStatus::Image { index, suboptimal },
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) | Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
                AcquireStatus::OutOfDate
            }
            Err(vk::Result::TIMEOUT) | Err(vk::Result::NOT_READY) => AcquireStatus::Timeout,
            Err(_) => AcquireStatus::OutOfDate,
        }
    }

    pub(crate) fn present(
        &self,
        queue: vk::Queue,
        wait_sem: vk::Semaphore,
        image_index: u32,
    ) -> Result<bool> {
        let wait = [wait_sem];
        let swapchains = [self.swapchain];
        let indices = [image_index];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait)
            .swapchains(&swapchains)
            .image_indices(&indices);
        let suboptimal = unsafe { self.swapchain_loader.queue_present(queue, &info) }?;
        Ok(suboptimal)
    }
}

impl Drop for VulkanSwapchain {
    fn drop(&mut self) {
        let _ = self.device.wait_idle();
        if self.swapchain != vk::SwapchainKHR::null() {
            unsafe {
                self.swapchain_loader
                    .destroy_swapchain(self.swapchain, None)
            };
        }
        unsafe { self.surface_loader.destroy_surface(self.surface, None) };
    }
}
