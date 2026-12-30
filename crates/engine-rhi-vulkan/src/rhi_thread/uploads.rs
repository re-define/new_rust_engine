//! Fresh images upload on the transfer queue. Resident image updates and
//! every transition to shader-read layout execute on the graphics queue.
use crate::convert::{vk_buffer, vk_extent3d, vk_image, vk_image_layout};
use ash::vk::{self, AccessFlags2 as Access, ImageLayout as Layout, PipelineStageFlags2 as Stage};
use engine_rhi::{ImageLayout, StagingImageCopyCmd};

fn shader_stages() -> Stage {
    Stage::COMPUTE_SHADER | Stage::FRAGMENT_SHADER
}

fn barrier(copy: &StagingImageCopyCmd) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .image(vk_image(copy.dst_image))
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: copy.mip_levels.max(1),
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn prepare(copy: &StagingImageCopyCmd) -> vk::ImageMemoryBarrier2<'static> {
    let src = if copy.old_layout == ImageLayout::Undefined {
        Stage::NONE
    } else {
        shader_stages()
    };
    barrier(copy)
        .src_stage_mask(src)
        .src_access_mask(Access::NONE)
        .dst_stage_mask(Stage::COPY)
        .dst_access_mask(Access::TRANSFER_WRITE)
        .old_layout(vk_image_layout(copy.old_layout))
        .new_layout(Layout::TRANSFER_DST_OPTIMAL)
}

fn finish(copy: &StagingImageCopyCmd) -> vk::ImageMemoryBarrier2<'static> {
    // The transfer timeline provides availability for cross-queue uploads.
    let (src, access) = if copy.old_layout == ImageLayout::Undefined {
        (Stage::NONE, Access::NONE)
    } else {
        (Stage::COPY, Access::TRANSFER_WRITE)
    };
    barrier(copy)
        .src_stage_mask(src)
        .src_access_mask(access)
        .dst_stage_mask(shader_stages())
        .dst_access_mask(Access::SHADER_SAMPLED_READ)
        .old_layout(Layout::TRANSFER_DST_OPTIMAL)
        .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
}

fn transition(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    copies: &[&StagingImageCopyCmd],
    build: fn(&StagingImageCopyCmd) -> vk::ImageMemoryBarrier2<'static>,
) {
    let barriers: Vec<_> = copies.iter().map(|c| build(c)).collect();
    let dep = vk::DependencyInfo::default().image_memory_barriers(&barriers);
    unsafe { device.cmd_pipeline_barrier2(cmd, &dep) };
}

pub(super) fn make_sampled(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    copies: &[&StagingImageCopyCmd],
) {
    transition(device, cmd, copies, finish);
}

pub(super) fn copy(device: &ash::Device, cmd: vk::CommandBuffer, copies: &[&StagingImageCopyCmd]) {
    transition(device, cmd, copies, prepare);
    let mut regions = Vec::new();
    for ic in copies {
        regions.clear();
        regions.extend(ic.regions.iter().map(|r| {
            let [x, y, z] = r.dst_offset;
            vk::BufferImageCopy::default()
                .buffer_offset(r.buffer_offset)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: r.mip_level,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_offset(vk::Offset3D { x, y, z })
                .image_extent(vk_extent3d(r.extent))
        }));
        unsafe {
            device.cmd_copy_buffer_to_image(
                cmd,
                vk_buffer(ic.src_buffer),
                vk_image(ic.dst_image),
                Layout::TRANSFER_DST_OPTIMAL,
                &regions,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::{BufferHandle, ImageHandle};

    #[test]
    fn fresh_and_resident_uploads_keep_distinct_queue_dependencies() {
        let mut image = StagingImageCopyCmd {
            src_buffer: BufferHandle::null(),
            dst_image: ImageHandle::null(),
            mip_levels: 0,
            old_layout: ImageLayout::Undefined,
            regions: vec![],
        };
        let fresh = prepare(&image);
        assert_eq!(fresh.src_stage_mask, Stage::NONE);
        assert_eq!(fresh.dst_access_mask, Access::TRANSFER_WRITE);
        assert_eq!(fresh.subresource_range.level_count, 1);
        let acquire = finish(&image);
        assert_eq!(acquire.src_stage_mask, Stage::NONE);
        assert_eq!(fresh.new_layout, acquire.old_layout);
        assert_eq!(acquire.src_access_mask, Access::NONE);
        assert_eq!(acquire.dst_access_mask, Access::SHADER_SAMPLED_READ);

        image.old_layout = ImageLayout::ShaderReadOnlyOptimal;
        image.mip_levels = 4;
        let patch = prepare(&image);
        let ready = finish(&image);
        assert_eq!(
            patch.src_stage_mask,
            Stage::COMPUTE_SHADER | Stage::FRAGMENT_SHADER
        );
        assert_eq!(patch.old_layout, ready.new_layout);
        assert_eq!(ready.src_stage_mask, Stage::COPY);
        assert_eq!(ready.src_access_mask, Access::TRANSFER_WRITE);
        assert_eq!(ready.dst_stage_mask, patch.src_stage_mask);
        assert_eq!(ready.subresource_range.level_count, 4);
    }
}
