//! Translate one compiled pass while the owning batch command buffer is recording.
use crate::{
    BindlessHeap, VulkanDevice,
    commands::{BarrierPlan, CompiledPassSubmit, DynamicAttachmentDesc},
};
use ash::vk;

fn attachment(a: &DynamicAttachmentDesc) -> vk::RenderingAttachmentInfo<'static> {
    vk::RenderingAttachmentInfo::default()
        .image_view(a.view)
        .image_layout(a.layout)
        .load_op(a.load_op)
        .store_op(a.store_op)
        .clear_value(a.clear_value)
}

/// Returns the number of secondary command buffers executed.
pub(super) fn record_pass(
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    cmd: vk::CommandBuffer,
    ev_bank: &[vk::Event],
    pass: &CompiledPassSubmit,
) -> u32 {
    let vk = &device.device;
    let mut secondary_executed = 0;
    let sync = |plan: &BarrierPlan, op| record_sync(&device.device, cmd, plan, op);
    unsafe {
        let bind_compute =
            |barriers: &BarrierPlan, pipeline: vk::Pipeline, push_constants: &[u8]| {
                sync(barriers, BarrierOp::Pipeline);
                vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                vk.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    bindless.pipeline_layout,
                    0,
                    &[bindless.set],
                    &[],
                );
                if !push_constants.is_empty() {
                    vk.cmd_push_constants(
                        cmd,
                        bindless.pipeline_layout,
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
                if let Err(err) = dispatch.kernel.record(cmd) {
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
                    bind_compute(
                        &BarrierPlan::default(),
                        dispatch.fallback_pipeline,
                        &dispatch.fallback_push,
                    );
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
                vk.cmd_dispatch_indirect(cmd, *args_buffer, *args_offset);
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
                    .render_area(rendering.render_area)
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
                    vk.cmd_execute_commands(cmd, secondary_cmds);
                    secondary_executed += secondary_cmds.len() as u32;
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
                    .image_extent(*extent)];
                vk.cmd_copy_image_to_buffer(cmd, *src_image, *src_layout, *dst_buffer, &region);
            }
            CompiledPassSubmit::FillBuffer {
                barriers,
                buffer,
                value,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline);
                vk.cmd_fill_buffer(cmd, *buffer, 0, vk::WHOLE_SIZE, *value);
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
                vk.cmd_copy_buffer(cmd, *src, *dst, &reg);
            }
        }
    }
    secondary_executed
}

enum BarrierOp {
    Pipeline,
    Set(vk::Event),
    Wait(vk::Event),
}

fn record_sync(device: &ash::Device, cmd: vk::CommandBuffer, plan: &BarrierPlan, op: BarrierOp) {
    if plan.is_empty() {
        return;
    }
    let (memory, images, buffers) = build_vk_barriers(plan);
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
}

fn build_vk_barriers(
    plan: &BarrierPlan,
) -> (
    Vec<vk::MemoryBarrier2<'static>>,
    Vec<vk::ImageMemoryBarrier2<'static>>,
    Vec<vk::BufferMemoryBarrier2<'static>>,
) {
    let mem_barriers: Vec<vk::MemoryBarrier2<'static>> = plan
        .memory_barriers
        .iter()
        .map(|b| {
            vk::MemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
        })
        .collect();

    let img_barriers: Vec<vk::ImageMemoryBarrier2<'static>> = plan
        .image_barriers
        .iter()
        .map(|b| {
            vk::ImageMemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
                .old_layout(b.old_layout)
                .new_layout(b.new_layout)
                .image(b.image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: b.aspect,
                    base_mip_level: b.base_mip,
                    level_count: b.mip_count,
                    base_array_layer: b.base_layer,
                    layer_count: b.layer_count,
                })
        })
        .collect();

    let buf_barriers: Vec<vk::BufferMemoryBarrier2<'static>> = plan
        .buffer_barriers
        .iter()
        .map(|b| {
            vk::BufferMemoryBarrier2::default()
                .src_stage_mask(b.src_stage)
                .src_access_mask(b.src_access)
                .dst_stage_mask(b.dst_stage)
                .dst_access_mask(b.dst_access)
                .buffer(b.buffer)
                .offset(b.offset)
                .size(b.size)
        })
        .collect();

    (mem_barriers, img_barriers, buf_barriers)
}
