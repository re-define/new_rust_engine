//! Translate one compiled pass while the owning batch command buffer is recording.
use crate::convert::{
    BarrierFoldStats, build_vk_barriers_with_stats, from_vk_cmd, vk_buffer, vk_clear_value, vk_cmd,
    vk_extent3d, vk_image, vk_image_layout, vk_image_view, vk_load_op, vk_pipeline, vk_rect2d,
    vk_store_op,
};
use crate::{
    BindlessHeap, VulkanDevice,
    commands::{BarrierPlan, CompiledPassSubmit, DynamicAttachmentDesc},
};
use ash::vk;

fn attachment(a: &DynamicAttachmentDesc) -> vk::RenderingAttachmentInfo<'static> {
    vk::RenderingAttachmentInfo::default()
        .image_view(vk_image_view(a.view))
        .image_layout(vk_image_layout(a.layout))
        .load_op(vk_load_op(a.load_op))
        .store_op(vk_store_op(a.store_op))
        .clear_value(vk_clear_value(a.clear_value))
}

/// Returns `(secondary_cmdbufs_executed, barrier_fold_stats)`.
pub(super) fn record_pass(
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    cmd: vk::CommandBuffer,
    ev_bank: &[vk::Event],
    pass: &CompiledPassSubmit,
) -> (u32, BarrierFoldStats) {
    let vk = &device.device;
    let mut secondary_executed = 0;
    let mut fold_stats = BarrierFoldStats::default();
    let mut sync = |plan: &BarrierPlan, op| {
        let s = record_sync(&device.device, cmd, plan, op);
        fold_stats.input_barriers += s.input_barriers;
        fold_stats.output_barriers += s.output_barriers;
        fold_stats.folded_buffer_barriers += s.folded_buffer_barriers;
        fold_stats.folded_image_barriers += s.folded_image_barriers;
    };
    unsafe {
        let mut bind_compute = |barriers: &BarrierPlan,
                                pipeline: engine_rhi::PipelineHandle,
                                push_constants: &[u8]| {
            sync(barriers, BarrierOp::Pipeline);
            vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, vk_pipeline(pipeline));
            vk.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                bindless.vk_pipeline_layout,
                0,
                &[bindless.vk_set],
                &[],
            );
            if !push_constants.is_empty() {
                vk.cmd_push_constants(
                    cmd,
                    bindless.vk_pipeline_layout,
                    vk::ShaderStageFlags::ALL,
                    0,
                    push_constants,
                );
            }
        };
        match pass {
            CompiledPassSubmit::External {
                name,
                barriers,
                dispatch,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                if let Err(err) = dispatch.kernel.record(from_vk_cmd(cmd)) {
                    eprintln!("[RHI] {name} evaluation failed, using spatial resolve: {err:#}");
                    // A failed provider may already have touched its output.
                    let dependency = [vk::MemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(
                            vk::AccessFlags2::SHADER_STORAGE_WRITE
                                | vk::AccessFlags2::SHADER_SAMPLED_READ,
                        )];
                    vk.cmd_pipeline_barrier2(
                        cmd,
                        &vk::DependencyInfo::default().memory_barriers(&dependency),
                    );
                    vk.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        vk_pipeline(dispatch.fallback_pipeline),
                    );
                    vk.cmd_bind_descriptor_sets(
                        cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        bindless.vk_pipeline_layout,
                        0,
                        &[bindless.vk_set],
                        &[],
                    );
                    if !dispatch.fallback_push.is_empty() {
                        vk.cmd_push_constants(
                            cmd,
                            bindless.vk_pipeline_layout,
                            vk::ShaderStageFlags::ALL,
                            0,
                            &dispatch.fallback_push,
                        );
                    }
                    let [x, y, z] = dispatch.groups;
                    vk.cmd_dispatch(cmd, x, y, z);
                }
            }
            CompiledPassSubmit::Acceleration {
                barriers, build, ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                build.record(device, cmd);
            }
            CompiledPassSubmit::BarrierOnly { barriers, .. } => {
                sync(barriers, BarrierOp::Pipeline);
            }
            CompiledPassSubmit::SetSplitEvent {
                event_idx,
                barriers,
                ..
            } => {
                let ev = ev_bank[*event_idx as usize];
                sync(barriers, BarrierOp::Set(ev));
            }
            CompiledPassSubmit::WaitSplitEvent {
                event_idx,
                barriers,
                ..
            } => {
                let ev = ev_bank[*event_idx as usize];
                sync(barriers, BarrierOp::Wait(ev));
            }
            CompiledPassSubmit::ComputeDispatch {
                barriers,
                pipeline,
                push_constants,
                groups,
                ..
            } => {
                bind_compute(barriers, *pipeline, push_constants);
                vk.cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
            }
            CompiledPassSubmit::ComputeDispatchIndirect {
                barriers,
                pipeline,
                push_constants,
                args_buffer,
                args_offset,
                ..
            } => {
                bind_compute(barriers, *pipeline, push_constants);
                vk.cmd_dispatch_indirect(cmd, vk_buffer(*args_buffer), *args_offset);
            }
            CompiledPassSubmit::GraphicsSecondary {
                barriers,
                rendering,
                secondary_cmds,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                let colors: Vec<_> = rendering.color_attachments.iter().map(attachment).collect();
                let depth_info = rendering.depth_attachment.as_ref().map(attachment);
                let mut render_info = vk::RenderingInfo::default()
                    .render_area(vk_rect2d(rendering.render_area))
                    .layer_count(1)
                    .color_attachments(&colors);
                if !secondary_cmds.is_empty() {
                    render_info =
                        render_info.flags(vk::RenderingFlags::CONTENTS_SECONDARY_COMMAND_BUFFERS);
                }
                if let Some(ref di) = depth_info {
                    render_info = render_info.depth_attachment(di);
                }
                vk.cmd_begin_rendering(cmd, &render_info);
                if !secondary_cmds.is_empty() {
                    let vk_cmds: Vec<vk::CommandBuffer> =
                        secondary_cmds.iter().copied().map(vk_cmd).collect();
                    vk.cmd_execute_commands(cmd, &vk_cmds);
                    secondary_executed += vk_cmds.len() as u32;
                }
                vk.cmd_end_rendering(cmd);
            }
            CompiledPassSubmit::CopyImageToBuffer {
                barriers,
                src_image,
                src_layout,
                dst_buffer,
                extent,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                let region = [vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk_extent3d(*extent))];
                vk.cmd_copy_image_to_buffer(
                    cmd,
                    vk_image(*src_image),
                    vk_image_layout(*src_layout),
                    vk_buffer(*dst_buffer),
                    &region,
                );
            }
            CompiledPassSubmit::FillBuffer {
                barriers,
                buffer,
                value,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                vk.cmd_fill_buffer(cmd, vk_buffer(*buffer), 0, vk::WHOLE_SIZE, *value);
            }
            CompiledPassSubmit::CopyBuffer {
                barriers,
                src,
                dst,
                size,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                let reg = [vk::BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: *size,
                }];
                vk.cmd_copy_buffer(cmd, vk_buffer(*src), vk_buffer(*dst), &reg);
            }
        }
    }
    (secondary_executed, fold_stats)
}

enum BarrierOp {
    Pipeline,
    Set(vk::Event),
    Wait(vk::Event),
}

fn record_sync(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    plan: &BarrierPlan,
    op: BarrierOp,
) -> BarrierFoldStats {
    if plan.is_empty() {
        return BarrierFoldStats::default();
    }
    let (memory, images, buffers, stats) = build_vk_barriers_with_stats(plan);
    let dep = vk::DependencyInfo::default()
        .memory_barriers(&memory)
        .image_memory_barriers(&images)
        .buffer_memory_barriers(&buffers);
    unsafe {
        match op {
            BarrierOp::Pipeline => device.cmd_pipeline_barrier2(cmd, &dep),
            BarrierOp::Set(event) => device.cmd_set_event2(cmd, event, &dep),
            BarrierOp::Wait(event) => device.cmd_wait_events2(cmd, &[event], &[dep]),
        }
    }
    stats
}
