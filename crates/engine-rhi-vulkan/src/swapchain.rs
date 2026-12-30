//! Cross-platform Vulkan Swapchain with `VK_KHR_swapchain_maintenance1` (EXT fallback -> legacy
//! `wait_idle`), `VK_KHR_present_wait2` + `VK_KHR_present_id2`, and `FIFO_LATEST_READY` support.

mod retirement;
mod surface;

use crate::convert::{from_vk_extent2d, vk_present_mode};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use anyhow::{Context, Result};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::{AcquireStatus, Extent2D, PresentMode, PresentPacing, SwapchainConfig};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use retirement::{PresentRetirement, SwapchainMaint1Loader};
use std::sync::Arc;
use surface::{
    SurfaceCaps, choose_composite_alpha, choose_format, choose_present_mode, choose_scaling_info,
    create_platform_surface, query_maint1_surface_details, query_surface_caps,
};

/// A presentation image and its checked-out binary `render_done` semaphore.
/// Under `VK_KHR_swapchain_maintenance1`, `render_done` is drawn from a fence-retired semaphore
/// pool so reuse is strictly spec-compliant (`VUID-vkQueueSubmit-pSignalSemaphores-00067`).
#[derive(Clone, Copy)]
pub(crate) struct SwapchainImage {
    pub index: u32,
    pub image: vk::Image,
    pub extent: vk::Extent2D,
    pub render_done: vk::Semaphore,
}

/// Vulkan Swapchain owned exclusively by the RHI Thread, created cross-platform
/// from `raw-window-handle` (Win32, Xlib, Xcb, Wayland, AppKit) with configurable HDR/PresentMode.
pub struct VulkanSwapchain {
    device: Arc<VulkanDevice>,
    surface_loader: ash::khr::surface::Instance,
    surface_caps2_loader: Option<ash::khr::get_surface_capabilities2::Instance>,
    swapchain_loader: ash::khr::swapchain::Device,
    maint1_loader: Option<SwapchainMaint1Loader>,
    present_wait2_loader: Option<ash::khr::present_wait2::Device>,
    surface: vk::SurfaceKHR,
    pub(crate) swapchain: vk::SwapchainKHR,
    pub config: SwapchainConfig,
    pub extent: Extent2D,
    /// Raw images of the current swapchain. Under legacy mode (no `swapchain_maintenance1`),
    /// each image owns its per-image `render_done` semaphore directly.
    raw_images: Vec<(vk::Image, vk::Semaphore)>,
    retirement: PresentRetirement,
    /// Modes compatible with `active_present_mode` without recreating the swapchain.
    compatible_present_modes: Vec<vk::PresentModeKHR>,
    active_present_mode: vk::PresentModeKHR,
    pending_present_mode: Option<vk::PresentModeKHR>,
    present_id2_active: bool,
    present_wait2_active: bool,
    next_present_id: u64,
    last_present_id: u64,
}

impl VulkanSwapchain {
    pub fn with_config(
        device: Arc<VulkanDevice>,
        window_handle: RawWindowHandle,
        display_handle: RawDisplayHandle,
        extent: [u32; 2],
        config: SwapchainConfig,
    ) -> Result<Self> {
        let surface_loader = ash::khr::surface::Instance::load(&device.entry, &device.instance);
        let surface_caps2_loader = device.surface_caps2_enabled.then(|| {
            ash::khr::get_surface_capabilities2::Instance::load(&device.entry, &device.instance)
        });
        let swapchain_loader = ash::khr::swapchain::Device::load(&device.instance, &device.device);
        let maint1_loader = SwapchainMaint1Loader::load(&device);
        let present_wait2_loader = device
            .supports_present_wait2
            .then(|| ash::khr::present_wait2::Device::load(&device.instance, &device.device));
        let surface = create_platform_surface(&device, window_handle, display_handle)?;

        let mut sc = Self {
            device,
            surface_loader,
            surface_caps2_loader,
            swapchain_loader,
            maint1_loader,
            present_wait2_loader,
            surface,
            swapchain: vk::SwapchainKHR::null(),
            config,
            extent: Extent2D {
                width: extent[0].max(1),
                height: extent[1].max(1),
            },
            raw_images: Vec::new(),
            retirement: PresentRetirement::default(),
            compatible_present_modes: Vec::new(),
            active_present_mode: vk::PresentModeKHR::FIFO,
            pending_present_mode: None,
            present_id2_active: false,
            present_wait2_active: false,
            next_present_id: 1,
            last_present_id: 0,
        };
        sc.recreate(extent)?;
        Ok(sc)
    }

    /// Request a live present-mode change. When `VK_KHR_swapchain_maintenance1` reports the new
    /// mode as compatible with the current swapchain, the switch takes effect on the very next
    /// `vkQueuePresentKHR` with zero swapchain recreation; returns `true` if a recreate is needed.
    pub fn request_present_mode(&mut self, mode: PresentMode) -> bool {
        self.config.preferred_present_mode = mode;
        let vk_mode = vk_present_mode(mode);
        if vk_mode == self.active_present_mode {
            self.pending_present_mode = None;
            return false;
        }
        if self.maint1_loader.is_some() && self.compatible_present_modes.contains(&vk_mode) {
            self.pending_present_mode = Some(vk_mode);
            false
        } else {
            true
        }
    }

    /// Non-blocking reclamation of signaled present fences, pooled semaphores, and retired swapchains.
    pub(crate) fn reap_completed(&mut self) {
        if self.maint1_loader.is_some() {
            self.retirement
                .reap_completed(&self.device, &self.swapchain_loader);
        }
    }

    /// Returns false when the surface is minimized or changed during recreation.
    pub fn recreate(&mut self, desired_extent: [u32; 2]) -> Result<bool> {
        self.reap_completed();

        let SurfaceCaps {
            caps,
            present_id2,
            present_wait2,
        } = query_surface_caps(
            &self.device,
            &self.surface_loader,
            self.surface_caps2_loader.as_ref(),
            self.surface,
            self.present_wait2_loader.is_some(),
        )?;
        let mut extent = if caps.current_extent.width != u32::MAX {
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
            return Ok(false);
        }

        let formats = unsafe {
            self.surface_loader
                .get_physical_device_surface_formats(self.device.physical_device, self.surface)
        }?;
        anyhow::ensure!(
            !formats.is_empty(),
            "surface exposes no Vulkan image formats"
        );
        let chosen = choose_format(&self.config, &formats);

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
        let present_mode = choose_present_mode(
            &self.config,
            self.device.supports_fifo_latest_ready,
            &present_modes,
        );
        let use_maint1 = self.maint1_loader.is_some();
        let (compat_modes, scaling_caps) = query_maint1_surface_details(
            &self.device,
            self.surface_caps2_loader.as_ref(),
            self.surface,
            use_maint1,
            present_mode,
        );

        let mut create_flags = vk::SwapchainCreateFlagsKHR::empty();
        if present_id2 {
            create_flags |= vk::SwapchainCreateFlagsKHR::PRESENT_ID_2;
        }
        if present_wait2 {
            create_flags |= vk::SwapchainCreateFlagsKHR::PRESENT_WAIT_2;
        }
        let mut scaling_info = choose_scaling_info(scaling_caps, &mut extent);

        let old = self.swapchain;
        if old != vk::SwapchainKHR::null() && !use_maint1 {
            // Legacy path without `VK_KHR_swapchain_maintenance1` must stall before retiring `old`.
            self.device.wait_idle()?;
        }

        let mut modes_info =
            vk::SwapchainPresentModesCreateInfoKHR::default().present_modes(&compat_modes);
        let mut info = vk::SwapchainCreateInfoKHR::default()
            .flags(create_flags)
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(chosen.format)
            .image_color_space(chosen.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(choose_composite_alpha(caps.supported_composite_alpha))
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old);
        if use_maint1 && !compat_modes.is_empty() {
            info = info.push(&mut modes_info);
        }
        if let Some(ref mut sc_info) = scaling_info {
            info = info.push(sc_info);
        }

        let created = unsafe { self.swapchain_loader.create_swapchain(&info, None) };
        // Supplying `oldSwapchain` retires it even if `create_swapchain` fails.
        self.retire_current_swapchain();
        self.swapchain = match created {
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(false),
            result => result.context("create VkSwapchainKHR")?,
        };
        // Clean up even a partially created image set if enumeration or allocation fails.
        if let Err(error) = self.load_images() {
            self.retire_current_swapchain();
            return Err(error);
        }
        self.extent = from_vk_extent2d(extent);
        self.compatible_present_modes = compat_modes;
        self.active_present_mode = present_mode;
        self.pending_present_mode = None;
        self.present_id2_active = present_id2;
        self.present_wait2_active = present_wait2;
        self.next_present_id = 1;
        self.last_present_id = 0;
        self.reap_completed();
        Ok(true)
    }

    fn load_images(&mut self) -> Result<()> {
        let images = unsafe { self.swapchain_loader.get_swapchain_images(self.swapchain) }
            .context("enumerate swapchain images")?;
        if self.maint1_loader.is_some() {
            self.retirement
                .ensure_semaphore_pool(&self.device, images.len() + MAX_FRAMES_IN_FLIGHT)?;
            self.raw_images.reserve(images.len());
            for image in images {
                self.raw_images.push((image, vk::Semaphore::null()));
            }
        } else {
            self.raw_images.reserve(images.len());
            for image in images {
                let render_done = unsafe {
                    self.device
                        .device
                        .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
                }
                .context("create swapchain presentation semaphore")?;
                self.raw_images.push((image, render_done));
            }
        }
        Ok(())
    }

    fn retire_current_swapchain(&mut self) {
        for (_, sem) in self.raw_images.drain(..) {
            if sem != vk::Semaphore::null() {
                unsafe { self.device.device.destroy_semaphore(sem, None) };
            }
        }
        let swapchain = std::mem::replace(&mut self.swapchain, vk::SwapchainKHR::null());
        if swapchain == vk::SwapchainKHR::null() {
            return;
        }
        if self.maint1_loader.is_some() {
            self.retirement
                .retire_swapchain(&self.swapchain_loader, swapchain);
        } else {
            unsafe { self.swapchain_loader.destroy_swapchain(swapchain, None) };
        }
    }

    /// Optional low-latency scanout pacing via `VK_KHR_present_wait2` before acquiring the next image.
    fn wait_for_pacing(&self) {
        let PresentPacing::MaxFramesQueued(max_queued) = self.config.pacing else {
            return;
        };
        if !self.present_wait2_active || self.swapchain == vk::SwapchainKHR::null() {
            return;
        }
        let target_id = self.last_present_id.saturating_sub(u64::from(max_queued));
        if target_id == 0 {
            return;
        }
        if let Some(loader) = &self.present_wait2_loader {
            let info = vk::PresentWait2InfoKHR::default()
                .present_id(target_id)
                .timeout(100_000_000);
            let _ = unsafe { loader.wait_for_present2(self.swapchain, &info) };
        }
    }

    pub(crate) fn acquire_next_image(
        &mut self,
        signal_sem: vk::Semaphore,
    ) -> Result<AcquireStatus> {
        self.reap_completed();
        self.wait_for_pacing();
        // Bounded 100 ms timeout prevents live resize deadlocks on the RHI thread.
        Ok(
            match unsafe {
                self.swapchain_loader.acquire_next_image(
                    self.swapchain,
                    100_000_000,
                    signal_sem,
                    vk::Fence::null(),
                )
            } {
                Ok((index, suboptimal)) => AcquireStatus::Image { index, suboptimal },
                Err(vk::Result::ERROR_DEVICE_LOST) => AcquireStatus::DeviceLost,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => AcquireStatus::OutOfDate,
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => AcquireStatus::Timeout,
                Err(error) => return Err(error).context("acquire swapchain image"),
            },
        )
    }

    /// Bind an acquired swapchain image index to a guaranteed-idle `render_done` semaphore.
    pub(crate) fn checkout_image(&mut self, index: u32) -> Result<SwapchainImage> {
        let (image, legacy_sem) = self.raw_images[index as usize];
        let render_done = if self.maint1_loader.is_some() {
            self.retirement.checkout_semaphore(&self.device)?
        } else {
            legacy_sem
        };
        Ok(SwapchainImage {
            index,
            image,
            extent: vk::Extent2D {
                width: self.extent.width,
                height: self.extent.height,
            },
            render_done,
        })
    }

    /// Release an acquired image that will not be presented (e.g. submission aborted).
    pub(crate) fn release_image(&mut self, img: SwapchainImage) {
        if let Some(maint1) = &self.maint1_loader {
            if self.swapchain != vk::SwapchainKHR::null() {
                let _ = maint1.release_image(self.swapchain, img.index);
            }
            self.retirement.return_semaphore(img.render_done);
        }
    }

    pub(crate) fn present(
        &mut self,
        queue: vk::Queue,
        image: SwapchainImage,
        submit_tl: u64,
    ) -> Result<bool, vk::Result> {
        let wait = [image.render_done];
        let swapchains = [self.swapchain];
        let indices = [image.index];

        let use_maint1 = self.maint1_loader.is_some();
        let fence = if use_maint1 {
            Some(self.retirement.acquire_fence(&self.device)?)
        } else {
            None
        };
        let fence_arr = [fence.unwrap_or(vk::Fence::null())];
        let mut fence_info = vk::SwapchainPresentFenceInfoKHR::default().fences(&fence_arr);

        let mode_switch = if use_maint1 {
            self.pending_present_mode
        } else {
            None
        };
        let mode_arr = [mode_switch.unwrap_or(self.active_present_mode)];
        let mut mode_info = vk::SwapchainPresentModeInfoKHR::default().present_modes(&mode_arr);

        let present_id = if self.present_id2_active {
            let id = self.next_present_id;
            self.next_present_id = self.next_present_id.wrapping_add(1).max(1);
            Some(id)
        } else {
            None
        };
        let id_arr = [present_id.unwrap_or(0)];
        let mut id_info = vk::PresentId2KHR::default().present_ids(&id_arr);

        let mut info = vk::PresentInfoKHR::default()
            .wait_semaphores(&wait)
            .swapchains(&swapchains)
            .image_indices(&indices);
        if fence.is_some() {
            info = info.push(&mut fence_info);
        }
        if mode_switch.is_some() {
            info = info.push(&mut mode_info);
        }
        if present_id.is_some() {
            info = info.push(&mut id_info);
        }

        let res = unsafe { self.swapchain_loader.queue_present(queue, &info) };
        if let Some(f) = fence {
            match res {
                Ok(_) => {
                    self.retirement
                        .record_present_ok(f, image.render_done, submit_tl);
                    if let Some(m) = mode_switch {
                        self.active_present_mode = m;
                        self.pending_present_mode = None;
                    }
                    if let Some(id) = present_id {
                        self.last_present_id = id;
                    }
                }
                Err(_) => {
                    self.retirement
                        .record_present_err(f, image.render_done, submit_tl);
                }
            }
        } else if res.is_ok()
            && let Some(id) = present_id
        {
            self.last_present_id = id;
        }
        res
    }
}

impl Drop for VulkanSwapchain {
    fn drop(&mut self) {
        // Best effort drain on shutdown, including device loss.
        let _ = self.device.wait_idle();
        self.retire_current_swapchain();
        self.retirement
            .destroy_all(&self.device, &self.swapchain_loader);
        unsafe { self.surface_loader.destroy_surface(self.surface, None) };
    }
}
