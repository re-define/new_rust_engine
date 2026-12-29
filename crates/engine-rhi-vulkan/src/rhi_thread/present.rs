//! Coalesced swapchain resize, bounded-timeout acquisition, and final present blit.

use crate::convert::vk_image;
use crate::swapchain::{SwapchainImage, VulkanSwapchain};
use anyhow::{Result, bail};
use ash::vk;
use engine_rhi::{AcquireStatus, Extent2D, ImageHandle};
use std::sync::atomic::{AtomicU64, Ordering};

#[inline]
pub(super) fn pack_extent(ext: [u32; 2]) -> u64 {
    ((ext[0] as u64) << 32) | (ext[1] as u64)
}

#[inline]
pub(super) fn unpack_extent(packed: u64) -> [u32; 2] {
    [(packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32]
}

/// Coalesced swapchain resize + safe bounded-timeout acquire (never freezes on drag-resize).
/// Propagates fatal `VK_ERROR_DEVICE_LOST` so the RHI thread faults cleanly instead of spinning.
pub(super) fn acquire_swapchain_image(
    sc: &mut VulkanSwapchain,
    desired_extent: &AtomicU64,
    need_recreate: &mut bool,
    img_avail_sem: vk::Semaphore,
) -> Result<Option<SwapchainImage>> {
    let wanted = unpack_extent(desired_extent.load(Ordering::Acquire));
    let current = [sc.extent.width, sc.extent.height];
    let target = if wanted.contains(&0) { current } else { wanted };
    *need_recreate |= target != current || sc.swapchain == vk::SwapchainKHR::null();

    // One immediate retry for an out-of-date surface during a resize. A second
    // resize is coalesced with the next frame, preserving the bounded wait.
    for _ in 0..2 {
        if *need_recreate {
            if !sc.recreate(target)? {
                return Ok(None);
            }
            *need_recreate = false;
        }
        match sc.acquire_next_image(img_avail_sem)? {
            AcquireStatus::Image { index, suboptimal } => {
                *need_recreate = suboptimal;
                return Ok(Some(sc.images[index as usize]));
            }
            AcquireStatus::OutOfDate => *need_recreate = true,
            AcquireStatus::Timeout => return Ok(None),
            AcquireStatus::DeviceLost => bail!("Vulkan device lost during swapchain acquire"),
        }
    }
    Ok(None)
}

/// Record layout transitions + linear blit from `src_img` (`TRANSFER_SRC_OPTIMAL`) into `dst_img`
/// and transition `dst_img` into `PRESENT_SRC_KHR`.
pub(super) unsafe fn record_swapchain_blit(
    vk: &ash::Device,
    cmd: vk::CommandBuffer,
    src_img: ImageHandle,
    src_ext: Extent2D,
    dst_img: vk::Image,
    dst_ext: vk::Extent2D,
) {
    let color_range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let to_dst = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags2::BLIT,
        )
        .src_access_mask(vk::AccessFlags2::NONE)
        .dst_stage_mask(vk::PipelineStageFlags2::BLIT)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .image(dst_img)
        .subresource_range(color_range)];
    let dep_dst = vk::DependencyInfo::default().image_memory_barriers(&to_dst);

    let subresource = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let blit = [vk::ImageBlit::default()
        .src_subresource(subresource)
        .src_offsets([
            vk::Offset3D { x: 0, y: 0, z: 0 },
            vk::Offset3D {
                x: src_ext.width as i32,
                y: src_ext.height as i32,
                z: 1,
            },
        ])
        .dst_subresource(subresource)
        .dst_offsets([
            vk::Offset3D { x: 0, y: 0, z: 0 },
            vk::Offset3D {
                x: dst_ext.width as i32,
                y: dst_ext.height as i32,
                z: 1,
            },
        ])];

    let to_present = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::BLIT)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::BOTTOM_OF_PIPE)
        .dst_access_mask(vk::AccessFlags2::NONE)
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
        .image(dst_img)
        .subresource_range(color_range)];
    let dep_pres = vk::DependencyInfo::default().image_memory_barriers(&to_present);

    unsafe {
        vk.cmd_pipeline_barrier2(cmd, &dep_dst);
        vk.cmd_blit_image(
            cmd,
            vk_image(src_img),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            dst_img,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &blit,
            vk::Filter::LINEAR,
        );
        vk.cmd_pipeline_barrier2(cmd, &dep_pres);
    }
}
