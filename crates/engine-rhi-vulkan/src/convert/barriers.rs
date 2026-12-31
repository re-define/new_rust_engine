//! Synchronization2 global memory barrier folding (`r.Vulkan.UseMemoryBarrierOpt`).

use super::{vk_access_flags, vk_image, vk_image_aspect, vk_image_layout, vk_stage_flags};
use ash::vk;
use engine_rhi::BarrierPlan;

/// Telemetry summary of Sync2 global memory barrier folding (`r.Vulkan.UseMemoryBarrierOpt`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BarrierFoldStats {
    pub input_barriers: usize,
    pub output_barriers: usize,
}

/// Lower a logical `BarrierPlan` into minimal Vulkan 1.3 Synchronization2 structures with zero
/// per-pass heap allocations when reusing `img_barriers`:
/// - All `MemoryBarrierDesc`, all `BufferBarrierDesc` (no queue-family ownership transfer),
///   and all layout-preserving `ImageBarrierDesc` (`old_layout == new_layout`) merge their
///   `(src_stage, src_access, dst_stage, dst_access)` masks into an inline `Option<VkMemoryBarrier2>`.
/// - Only actual image layout transitions (`old_layout != new_layout`) append to `img_barriers`.
pub(crate) fn build_vk_barriers_into(
    plan: &BarrierPlan,
    img_barriers: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> (Option<vk::MemoryBarrier2<'static>>, BarrierFoldStats) {
    img_barriers.clear();
    let input_barriers =
        plan.memory_barriers.len() + plan.image_barriers.len() + plan.buffer_barriers.len();
    let mut has_global = false;
    let mut g_src_stage = vk::PipelineStageFlags2::NONE;
    let mut g_src_access = vk::AccessFlags2::NONE;
    let mut g_dst_stage = vk::PipelineStageFlags2::NONE;
    let mut g_dst_access = vk::AccessFlags2::NONE;
    let mut merge_global = |src_stage, src_access, dst_stage, dst_access| {
        has_global = true;
        g_src_stage |= vk_stage_flags(src_stage);
        g_src_access |= vk_access_flags(src_access);
        g_dst_stage |= vk_stage_flags(dst_stage);
        g_dst_access |= vk_access_flags(dst_access);
    };

    for b in &plan.memory_barriers {
        merge_global(b.src_stage, b.src_access, b.dst_stage, b.dst_access);
    }

    for b in &plan.buffer_barriers {
        merge_global(b.src_stage, b.src_access, b.dst_stage, b.dst_access);
    }

    for b in &plan.image_barriers {
        if b.old_layout == b.new_layout {
            merge_global(b.src_stage, b.src_access, b.dst_stage, b.dst_access);
        } else {
            img_barriers.push(
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk_stage_flags(b.src_stage))
                    .src_access_mask(vk_access_flags(b.src_access))
                    .dst_stage_mask(vk_stage_flags(b.dst_stage))
                    .dst_access_mask(vk_access_flags(b.dst_access))
                    .old_layout(vk_image_layout(b.old_layout))
                    .new_layout(vk_image_layout(b.new_layout))
                    .image(vk_image(b.image))
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk_image_aspect(b.aspect),
                        base_mip_level: b.base_mip,
                        level_count: b.mip_count,
                        base_array_layer: b.base_layer,
                        layer_count: b.layer_count,
                    }),
            );
        }
    }

    let mem_barrier = has_global.then(|| {
        vk::MemoryBarrier2::default()
            .src_stage_mask(g_src_stage)
            .src_access_mask(g_src_access)
            .dst_stage_mask(g_dst_stage)
            .dst_access_mask(g_dst_access)
    });

    let output_barriers = usize::from(mem_barrier.is_some()) + img_barriers.len();
    let stats = BarrierFoldStats {
        input_barriers,
        output_barriers,
    };
    (mem_barrier, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::{
        AccessFlags, BufferBarrierDesc, BufferHandle, ImageAspect, ImageBarrierDesc, ImageHandle,
        ImageLayout, MemoryBarrierDesc, StageFlags, WHOLE_SIZE,
    };

    #[test]
    fn sync2_folds_buffers_and_same_layout_images_into_single_memory_barrier() {
        let plan = BarrierPlan {
            memory_barriers: vec![MemoryBarrierDesc {
                src_stage: StageFlags::TRANSFER,
                src_access: AccessFlags::TRANSFER_WRITE,
                dst_stage: StageFlags::COMPUTE_SHADER,
                dst_access: AccessFlags::SHADER_READ,
            }],
            buffer_barriers: vec![
                BufferBarrierDesc {
                    buffer: BufferHandle::from_raw(1),
                    offset: 0,
                    size: WHOLE_SIZE,
                    src_stage: StageFlags::COMPUTE_SHADER,
                    src_access: AccessFlags::SHADER_STORAGE_WRITE,
                    dst_stage: StageFlags::DRAW_INDIRECT,
                    dst_access: AccessFlags::INDIRECT_COMMAND_READ,
                },
                BufferBarrierDesc {
                    buffer: BufferHandle::from_raw(2),
                    offset: 0,
                    size: WHOLE_SIZE,
                    src_stage: StageFlags::COMPUTE_SHADER,
                    src_access: AccessFlags::SHADER_STORAGE_WRITE,
                    dst_stage: StageFlags::VERTEX_SHADER,
                    dst_access: AccessFlags::SHADER_STORAGE_READ,
                },
            ],
            image_barriers: vec![
                // Same-layout UAV->UAV image barrier: must fold into global MemoryBarrier2.
                ImageBarrierDesc::full_range(
                    ImageHandle::from_raw(10),
                    ImageAspect::COLOR,
                    (
                        StageFlags::COMPUTE_SHADER,
                        AccessFlags::SHADER_STORAGE_WRITE,
                        ImageLayout::General,
                    ),
                    (
                        StageFlags::COMPUTE_SHADER,
                        AccessFlags::SHADER_STORAGE_READ,
                        ImageLayout::General,
                    ),
                ),
                // Layout transition: must remain a VkImageMemoryBarrier2.
                ImageBarrierDesc::full_range(
                    ImageHandle::from_raw(11),
                    ImageAspect::COLOR,
                    (
                        StageFlags::COLOR_ATTACHMENT_OUTPUT,
                        AccessFlags::COLOR_ATTACHMENT_WRITE,
                        ImageLayout::ColorAttachmentOptimal,
                    ),
                    (
                        StageFlags::PRE_RASTERIZATION_SHADERS | StageFlags::FRAGMENT_SHADER,
                        AccessFlags::SHADER_SAMPLED_READ,
                        ImageLayout::ShaderReadOnlyOptimal,
                    ),
                ),
            ],
        };

        let mut img = Vec::new();
        let (mem, stats) = build_vk_barriers_into(&plan, &mut img);
        assert_eq!(stats.input_barriers, 5);
        assert_eq!(stats.output_barriers, 2);
        let mem = mem.expect("folded global memory barrier");
        assert_eq!(img.len(), 1);
        assert!(img[0].dst_stage_mask.contains(
            vk::PipelineStageFlags2::PRE_RASTERIZATION_SHADERS
                | vk::PipelineStageFlags2::FRAGMENT_SHADER
        ));
        assert_eq!(img[0].old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        assert_eq!(img[0].new_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert!(
            mem.src_stage_mask.contains(
                vk::PipelineStageFlags2::TRANSFER | vk::PipelineStageFlags2::COMPUTE_SHADER
            )
        );
        assert!(mem.dst_stage_mask.contains(
            vk::PipelineStageFlags2::DRAW_INDIRECT
                | vk::PipelineStageFlags2::VERTEX_SHADER
                | vk::PipelineStageFlags2::COMPUTE_SHADER
        ));
    }
}
