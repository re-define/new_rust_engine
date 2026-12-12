use crate::device::VulkanDevice;
use anyhow::{Context, Result, bail};
use ash::vk;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::sync::Arc;

/// Outcome of a non-blocking / bounded-timeout `vkAcquireNextImageKHR`.
#[derive(Clone, Copy, Debug)]
pub enum AcquireStatus {
    Image { index: u32, suboptimal: bool },
    OutOfDate,
    Timeout,
}

/// Vulkan Swapchain owned exclusively by the RHI Thread, attached to `gpui`'s native
/// `ViewportSurface` popup window (`RawWindowHandle`).
pub struct VulkanSwapchain {
    device: Arc<VulkanDevice>,
    surface_loader: ash::khr::surface::Instance,
    swapchain_loader: ash::khr::swapchain::Device,
    pub surface: vk::SurfaceKHR,
    pub swapchain: vk::SwapchainKHR,
    pub format: vk::Format,
    pub extent: vk::Extent2D,
    pub images: Vec<vk::Image>,
    pub views: Vec<vk::ImageView>,
}

impl VulkanSwapchain {
    pub fn new(
        device: Arc<VulkanDevice>,
        window_handle: RawWindowHandle,
        _display_handle: RawDisplayHandle,
        extent: [u32; 2],
    ) -> Result<Self> {
        let surface_loader = ash::khr::surface::Instance::new(&device.entry, &device.instance);
        let swapchain_loader = ash::khr::swapchain::Device::new(&device.instance, &device.device);

        #[cfg(target_os = "windows")]
        let surface = {
            let RawWindowHandle::Win32(win32) = window_handle else {
                bail!("Expected Win32 RawWindowHandle on Windows");
            };
            let win32_loader =
                ash::khr::win32_surface::Instance::new(&device.entry, &device.instance);
            let hinstance = win32.hinstance.map(|h| h.get()).unwrap_or(0);
            let info = vk::Win32SurfaceCreateInfoKHR::default()
                .hwnd(win32.hwnd.get())
                .hinstance(hinstance);
            unsafe { win32_loader.create_win32_surface(&info, None) }
                .context("create Win32 VkSurfaceKHR")?
        };
        #[cfg(not(target_os = "windows"))]
        let surface: vk::SurfaceKHR = {
            let _ = window_handle;
            bail!("Non-Windows surface creation not implemented");
        };

        let mut sc = Self {
            device,
            surface_loader,
            swapchain_loader,
            surface,
            swapchain: vk::SwapchainKHR::null(),
            format: vk::Format::B8G8R8A8_UNORM,
            extent: vk::Extent2D {
                width: extent[0].max(1),
                height: extent[1].max(1),
            },
            images: Vec::new(),
            views: Vec::new(),
        };
        sc.recreate(extent)?;
        Ok(sc)
    }

    fn try_create_swapchain(
        &mut self,
        desired_extent: [u32; 2],
        old: vk::SwapchainKHR,
    ) -> Result<Option<(vk::SwapchainKHR, vk::Format, vk::Extent2D)>> {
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
        let chosen = formats
            .iter()
            .copied()
            .find(|f| {
                f.format == vk::Format::B8G8R8A8_UNORM
                    && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            })
            .unwrap_or(formats[0]);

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
        let present_mode = if present_modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        };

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
        Ok(Some((swapchain, chosen.format, extent)))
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
        for view in self.views.drain(..) {
            unsafe { self.device.device.destroy_image_view(view, None) };
        }
        self.images.clear();

        let old = self.swapchain;
        // Take ownership of `old` before creation: Vulkan retires `old` even if create_swapchain fails
        // mid-drag during a live Win32 resize!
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

        let Some((swapchain, format, extent)) = created else {
            return Ok(false);
        };

        let images = unsafe { self.swapchain_loader.get_swapchain_images(swapchain) }?;
        let mut views = Vec::with_capacity(images.len());
        for &img in &images {
            let vinfo = vk::ImageViewCreateInfo::default()
                .image(img)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            views.push(unsafe { self.device.device.create_image_view(&vinfo, None) }?);
        }

        self.swapchain = swapchain;
        self.format = format;
        self.extent = extent;
        self.images = images;
        self.views = views;
        Ok(true)
    }

    pub fn acquire_next_image(&self, signal_sem: vk::Semaphore) -> AcquireStatus {
        if self.swapchain == vk::SwapchainKHR::null() {
            return AcquireStatus::OutOfDate;
        }
        // Use a bounded 100 ms timeout so live Win32 drag-resizing can NEVER deadlock the RHI thread.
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

    pub fn present(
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
        for view in self.views.drain(..) {
            unsafe { self.device.device.destroy_image_view(view, None) };
        }
        if self.swapchain != vk::SwapchainKHR::null() {
            unsafe {
                self.swapchain_loader
                    .destroy_swapchain(self.swapchain, None)
            };
        }
        unsafe { self.surface_loader.destroy_surface(self.surface, None) };
    }
}
