//! Narrow native Vulkan escape hatches exclusively for vendor SDK plugins (e.g., `render-ngx`).
//!
//! Upper engine/render crates must never import this module; use `engine_rhi` traits and handles instead.

use crate::VulkanDevice;
use crate::convert::{vk_cmd, vk_format, vk_image, vk_image_view};
use anyhow::Result;
use ash::vk;
use engine_rhi::{CommandBufferHandle, Format, ImageHandle, ImageViewHandle};

#[inline]
pub fn raw_instance(device: &VulkanDevice) -> vk::Instance {
    device.instance.handle()
}

#[inline]
pub fn raw_physical_device(device: &VulkanDevice) -> vk::PhysicalDevice {
    device.physical_device
}

#[inline]
pub fn raw_device(device: &VulkanDevice) -> vk::Device {
    device.device.handle()
}

#[inline]
pub fn get_instance_proc_addr(device: &VulkanDevice) -> vk::PFN_vkGetInstanceProcAddr {
    device.entry.static_fn().get_instance_proc_addr
}

#[inline]
pub fn get_device_proc_addr(device: &VulkanDevice) -> vk::PFN_vkGetDeviceProcAddr {
    device.instance.fp_v1_0().get_device_proc_addr
}

#[inline]
pub fn to_vk_command_buffer(cmd: CommandBufferHandle) -> vk::CommandBuffer {
    vk_cmd(cmd)
}

#[inline]
pub fn to_vk_image(image: ImageHandle) -> vk::Image {
    vk_image(image)
}

#[inline]
pub fn to_vk_image_view(view: ImageViewHandle) -> vk::ImageView {
    vk_image_view(view)
}

#[inline]
pub fn to_vk_format(format: Format) -> vk::Format {
    vk_format(format)
}

/// Submit raw Vulkan commands synchronously on the graphics queue for vendor SDK feature creation.
pub fn immediate_submit_raw(
    device: &VulkanDevice,
    record: impl FnOnce(vk::CommandBuffer),
) -> Result<()> {
    device.immediate_submit_raw(record)
}
