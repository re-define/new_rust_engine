//! Fence-retired presentation semaphore pool and deferred swapchain retirement
//! for `VK_KHR_swapchain_maintenance1` (with EXT fallback).

use crate::device::{ExtensionVariant, VulkanDevice};
use anyhow::{Context, Result};
use ash::vk;
use std::collections::VecDeque;

pub(super) enum SwapchainMaint1Loader {
    Khr(ash::khr::swapchain_maintenance1::Device),
    Ext(ash::ext::swapchain_maintenance1::Device),
}

impl SwapchainMaint1Loader {
    pub(super) fn load(device: &VulkanDevice) -> Option<Self> {
        device.swapchain_maint1_variant.map(|v| match v {
            ExtensionVariant::Khr => Self::Khr(ash::khr::swapchain_maintenance1::Device::load(
                &device.instance,
                &device.device,
            )),
            ExtensionVariant::Ext => Self::Ext(ash::ext::swapchain_maintenance1::Device::load(
                &device.instance,
                &device.device,
            )),
        })
    }

    pub(super) fn release_image(&self, swapchain: vk::SwapchainKHR, index: u32) -> vk::Result {
        let indices = [index];
        let info = vk::ReleaseSwapchainImagesInfoKHR::default()
            .swapchain(swapchain)
            .image_indices(&indices);
        match self {
            Self::Khr(dev) => unsafe {
                (dev.fp().release_swapchain_images_khr)(dev.device(), &info)
            },
            Self::Ext(dev) => match unsafe { dev.release_swapchain_images(&info) } {
                Ok(()) => vk::Result::SUCCESS,
                Err(res) => res,
            },
        }
    }
}

struct InFlightPresent {
    /// Signaled by `vkQueuePresentKHR` via `SwapchainPresentFenceInfoKHR`. `None` only when
    /// `queue_present` returned an error (e.g. `OUT_OF_DATE_KHR`), in which case `submit_tl`
    /// gates retirement of `render_done` on the graphics timeline instead.
    fence: Option<vk::Fence>,
    render_done: vk::Semaphore,
    submit_tl: u64,
}

impl InFlightPresent {
    fn is_complete(&self, device: &VulkanDevice, completed_tl: u64) -> bool {
        match self.fence {
            Some(fence) => unsafe { device.device.get_fence_status(fence) }.unwrap_or(false),
            None => completed_tl >= self.submit_tl,
        }
    }

    fn destroy(self, vk: &ash::Device) {
        if let Some(fence) = self.fence {
            unsafe { vk.destroy_fence(fence, None) };
        }
        unsafe { vk.destroy_semaphore(self.render_done, None) };
    }
}

struct RetiredSwapchain {
    swapchain: vk::SwapchainKHR,
    in_flight: VecDeque<InFlightPresent>,
}

/// Owns the fence-retired `render_done` semaphore pool, present fence pool, in-flight present
/// queue, and deferred swapchains awaiting their last present fence.
#[derive(Default)]
pub(super) struct PresentRetirement {
    free_render_done: Vec<vk::Semaphore>,
    free_fences: Vec<vk::Fence>,
    in_flight_presents: VecDeque<InFlightPresent>,
    retired: Vec<RetiredSwapchain>,
}

impl PresentRetirement {
    pub(super) fn ensure_semaphore_pool(
        &mut self,
        device: &VulkanDevice,
        target_pool: usize,
    ) -> Result<()> {
        while self.free_render_done.len() + self.in_flight_presents.len() < target_pool {
            let sem = unsafe {
                device
                    .device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            }
            .context("create pooled presentation semaphore")?;
            self.free_render_done.push(sem);
        }
        Ok(())
    }

    pub(super) fn checkout_semaphore(&mut self, device: &VulkanDevice) -> Result<vk::Semaphore> {
        match self.free_render_done.pop() {
            Some(sem) => Ok(sem),
            None => unsafe {
                device
                    .device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            }
            .context("grow pooled presentation semaphore"),
        }
    }

    pub(super) fn return_semaphore(&mut self, sem: vk::Semaphore) {
        self.free_render_done.push(sem);
    }

    pub(super) fn acquire_fence(&mut self, device: &VulkanDevice) -> Result<vk::Fence, vk::Result> {
        if let Some(fence) = self.free_fences.pop() {
            return Ok(fence);
        }
        unsafe {
            device
                .device
                .create_fence(&vk::FenceCreateInfo::default(), None)
        }
    }

    pub(super) fn record_present_ok(
        &mut self,
        fence: vk::Fence,
        render_done: vk::Semaphore,
        submit_tl: u64,
    ) {
        self.in_flight_presents.push_back(InFlightPresent {
            fence: Some(fence),
            render_done,
            submit_tl,
        });
    }

    pub(super) fn record_present_err(
        &mut self,
        fence: vk::Fence,
        render_done: vk::Semaphore,
        submit_tl: u64,
    ) {
        // Per VK_KHR_swapchain_maintenance1 spec, on error the fence may never signal;
        // recycle the unsignaled fence and gate `render_done` retirement on `submit_tl`.
        self.free_fences.push(fence);
        self.in_flight_presents.push_back(InFlightPresent {
            fence: None,
            render_done,
            submit_tl,
        });
    }

    pub(super) fn retire_swapchain(
        &mut self,
        swapchain_loader: &ash::khr::swapchain::Device,
        swapchain: vk::SwapchainKHR,
    ) {
        let in_flight = std::mem::take(&mut self.in_flight_presents);
        if in_flight.is_empty() {
            unsafe { swapchain_loader.destroy_swapchain(swapchain, None) };
        } else {
            self.retired.push(RetiredSwapchain {
                swapchain,
                in_flight,
            });
        }
    }

    fn recycle_present(&mut self, device: &VulkanDevice, entry: InFlightPresent) {
        if let Some(fence) = entry.fence {
            if unsafe { device.device.reset_fences(&[fence]) }.is_ok() {
                self.free_fences.push(fence);
            } else {
                unsafe { device.device.destroy_fence(fence, None) };
            }
        }
        self.free_render_done.push(entry.render_done);
    }

    /// Non-blocking reclamation of signaled present fences, pooled semaphores, and retired swapchains.
    pub(super) fn reap_completed(
        &mut self,
        device: &VulkanDevice,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        let completed_tl = device.completed_graphics_timeline().unwrap_or(0);
        while let Some(front) = self.in_flight_presents.front() {
            if !front.is_complete(device, completed_tl) {
                break;
            }
            let done = self.in_flight_presents.pop_front().unwrap();
            self.recycle_present(device, done);
        }
        let mut i = 0;
        while i < self.retired.len() {
            let mut ready = true;
            while let Some(front) = self.retired[i].in_flight.front() {
                if !front.is_complete(device, completed_tl) {
                    ready = false;
                    break;
                }
                let done = self.retired[i].in_flight.pop_front().unwrap();
                self.recycle_present(device, done);
            }
            if ready && self.retired[i].in_flight.is_empty() {
                let old = self.retired.swap_remove(i);
                if old.swapchain != vk::SwapchainKHR::null() {
                    unsafe { swapchain_loader.destroy_swapchain(old.swapchain, None) };
                }
            } else {
                i += 1;
            }
        }
    }

    pub(super) fn destroy_all(
        &mut self,
        device: &VulkanDevice,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        let vk = &device.device;
        for old in self.retired.drain(..) {
            for entry in old.in_flight {
                entry.destroy(vk);
            }
            if old.swapchain != vk::SwapchainKHR::null() {
                unsafe { swapchain_loader.destroy_swapchain(old.swapchain, None) };
            }
        }
        for entry in self.in_flight_presents.drain(..) {
            entry.destroy(vk);
        }
        for sem in self.free_render_done.drain(..) {
            unsafe { vk.destroy_semaphore(sem, None) };
        }
        for fence in self.free_fences.drain(..) {
            unsafe { vk.destroy_fence(fence, None) };
        }
    }
}
