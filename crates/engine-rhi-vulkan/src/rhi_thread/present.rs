//! Coalesced swapchain resize, bounded-timeout acquisition, and final present blit.

use crate::convert::{vk_extent2d, vk_image};
use crate::swapchain::VulkanSwapchain;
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
) -> Result<Option<(u32, vk::Image, vk::Extent2D)>> {
    let wanted = unpack_extent(desired_extent.load(Ordering::Acquire));
    let want_valid = wanted[0] > 0 && wanted[1] > 0;
    let ext_changed = want_valid && (wanted[0] != sc.extent.width || wanted[1] != sc.extent.height);
    if *need_recreate || ext_changed || sc.swapchain == vk::SwapchainKHR::null() {
        let target = if want_valid {
            wanted
        } else {
            [sc.extent.width.max(1), sc.extent.height.max(1)]
        };
        match sc.recreate(target) {
            Ok(true) => *need_recreate = false,
            Ok(false) => {
                // Window minimized (0x0) -> skip presenting cleanly until restored
                *need_recreate = true;
            }
            Err(err) => {
                if err.downcast_ref::<vk::Result>().copied() == Some(vk::Result::ERROR_DEVICE_LOST)
                {
                    return Err(err);
                }
                // Transient mid-drag Win32 surface mismatch -> retry cleanly next frame
                *need_recreate = true;
            }
        }
    }

    if *need_recreate
        || sc.swapchain == vk::SwapchainKHR::null()
        || sc.extent.width == 0
        || sc.extent.height == 0
    {
        return Ok(None);
    }

    match sc.acquire_next_image(img_avail_sem) {
        AcquireStatus::Image { index, suboptimal } => {
            if suboptimal {
                *need_recreate = true;
            }
            Ok(Some((
                index,
                sc.vk_images[index as usize],
                vk_extent2d(sc.extent),
            )))
        }
        AcquireStatus::OutOfDate => {
            let target = if want_valid {
                wanted
            } else {
                [sc.extent.width.max(1), sc.extent.height.max(1)]
            };
            match sc.recreate(target) {
                Ok(true) => match sc.acquire_next_image(img_avail_sem) {
                    AcquireStatus::Image { index, .. } => Ok(Some((
                        index,
                        sc.vk_images[index as usize],
                        vk_extent2d(sc.extent),
                    ))),
                    AcquireStatus::DeviceLost => {
                        bail!("Vulkan device lost during swapchain re-acquire")
                    }
                    AcquireStatus::OutOfDate | AcquireStatus::Timeout => Ok(None),
                },
                Ok(false) => {
                    *need_recreate = true;
                    Ok(None)
                }
                Err(err) => {
                    if err.downcast_ref::<vk::Result>().copied()
                        == Some(vk::Result::ERROR_DEVICE_LOST)
                    {
                        return Err(err);
                    }
                    *need_recreate = true;
                    Ok(None)
                }
            }
        }
        AcquireStatus::Timeout => {
            // Mid-drag timeout: skip this frame's present cleanly without hanging!
            Ok(None)
        }
        AcquireStatus::DeviceLost => bail!("Vulkan device lost during swapchain acquire"),
    }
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
