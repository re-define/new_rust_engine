//! Translate compiled RDG passes into Vulkan 1.3 commands with bind-state deduplication
//! and optional worker-parallel secondary compute command buffer recording.
use crate::convert::{
    BarrierFoldStats, build_vk_barriers_into, from_vk_cmd, vk_buffer, vk_clear_value, vk_cmd,
    vk_extent3d, vk_image, vk_image_layout, vk_image_view, vk_load_op, vk_pipeline, vk_rect2d,
    vk_store_op,
};
use crate::mega::AccelerationBuild;
use crate::{BindlessHeap, VulkanDevice};
use anyhow::Result;
use ash::vk;
use engine_rhi::{
    BarrierPlan, CommandBufferHandle, CompiledPassSubmit, DynamicAttachmentDesc,
    DynamicRenderingPassDesc, ExternalDispatch, PipelineHandle,
};

/// Per-command-buffer compute bind-state tracker eliminating redundant
/// `vkCmdBindDescriptorSets` and `vkCmdBindPipeline` calls across consecutive passes,
/// plus a reusable barrier scratch buffer eliminating per-pass heap allocations.
#[derive(Default)]
pub(super) struct RecordState {
    compute_set_bound: bool,
    compute_pipeline: PipelineHandle,
    pub(super) bind_calls_saved: u32,
    pub(super) barrier_scratch: Vec<vk::ImageMemoryBarrier2<'static>>,
}

impl RecordState {
    #[inline]
    pub(super) fn reset_for_batch(&mut self) {
        self.compute_set_bound = false;
        self.compute_pipeline = PipelineHandle::null();
        self.bind_calls_saved = 0;
        self.barrier_scratch.clear();
    }

    #[inline]
    fn invalidate_compute(&mut self) {
        self.compute_set_bound = false;
        self.compute_pipeline = PipelineHandle::null();
    }
}

fn attachment(a: &DynamicAttachmentDesc) -> vk::RenderingAttachmentInfo<'static> {
    vk::RenderingAttachmentInfo::default()
        .image_view(vk_image_view(a.view))
        .image_layout(vk_image_layout(a.layout))
        .load_op(vk_load_op(a.load_op))
        .store_op(vk_store_op(a.store_op))
        .clear_value(vk_clear_value(a.clear_value))
}

unsafe fn record_compute_bind(
    vk: &ash::Device,
    bindless: &BindlessHeap,
    cmd: vk::CommandBuffer,
    pipeline: PipelineHandle,
    push_constants: &[u8],
    state: &mut RecordState,
) {
    unsafe {
        if state.compute_pipeline != pipeline {
            vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, vk_pipeline(pipeline));
            state.compute_pipeline = pipeline;
        } else {
            state.bind_calls_saved += 1;
        }
        if !state.compute_set_bound {
            vk.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                bindless.vk_pipeline_layout,
                0,
                &[bindless.vk_set],
                &[],
            );
            state.compute_set_bound = true;
        } else {
            state.bind_calls_saved += 1;
        }
        if !push_constants.is_empty() {
            vk.cmd_push_constants(
                cmd,
                bindless.vk_pipeline_layout,
                vk::ShaderStageFlags::ALL,
                0,
                push_constants,
            );
        }
    }
}

unsafe fn execute_secondary_cmds(
    vk: &ash::Device,
    cmd: vk::CommandBuffer,
    secondary_cmds: &[CommandBufferHandle],
) {
    let mut stack_cmds = [vk::CommandBuffer::null(); 16];
    if secondary_cmds.len() <= stack_cmds.len() {
        for (dst, &src) in stack_cmds.iter_mut().zip(secondary_cmds) {
            *dst = vk_cmd(src);
        }
        unsafe { vk.cmd_execute_commands(cmd, &stack_cmds[..secondary_cmds.len()]) };
    } else {
        let vk_cmds: Vec<vk::CommandBuffer> = secondary_cmds.iter().copied().map(vk_cmd).collect();
        unsafe { vk.cmd_execute_commands(cmd, &vk_cmds) };
    }
}

unsafe fn record_external_pass(
    vk: &ash::Device,
    bindless: &BindlessHeap,
    cmd: vk::CommandBuffer,
    name: &str,
    dispatch: &ExternalDispatch,
    state: &mut RecordState,
) {
    // External kernels (e.g. NGX DLSS) may freely modify compute bind state.
    state.invalidate_compute();
    if let Err(err) = unsafe { dispatch.kernel.record(from_vk_cmd(cmd)) } {
        eprintln!("[RHI] {name} evaluation failed, using spatial resolve: {err:#}");
        let dependency = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
            .dst_access_mask(
                vk::AccessFlags2::SHADER_STORAGE_WRITE | vk::AccessFlags2::SHADER_SAMPLED_READ,
            )];
        unsafe {
            vk.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&dependency),
            );
            record_compute_bind(
                vk,
                bindless,
                cmd,
                dispatch.fallback_pipeline,
                dispatch.fallback_push.as_slice(),
                state,
            );
            let [x, y, z] = dispatch.groups;
            vk.cmd_dispatch(cmd, x, y, z);
        }
    } else {
        state.invalidate_compute();
    }
}

unsafe fn record_graphics_secondary(
    vk: &ash::Device,
    cmd: vk::CommandBuffer,
    rendering: &DynamicRenderingPassDesc,
    secondary_cmds: &[CommandBufferHandle],
    state: &mut RecordState,
) -> u32 {
    let mut stack_colors = [vk::RenderingAttachmentInfo::default(); 8];
    let heap_colors: Vec<vk::RenderingAttachmentInfo<'_>>;
    let color_slice: &[vk::RenderingAttachmentInfo<'_>] =
        if rendering.color_attachments.len() <= stack_colors.len() {
            for (dst, src) in stack_colors.iter_mut().zip(&rendering.color_attachments) {
                *dst = attachment(src);
            }
            &stack_colors[..rendering.color_attachments.len()]
        } else {
            heap_colors = rendering.color_attachments.iter().map(attachment).collect();
            &heap_colors
        };
    let depth_info = rendering.depth_attachment.as_ref().map(attachment);
    let mut render_info = vk::RenderingInfo::default()
        .render_area(vk_rect2d(rendering.render_area))
        .layer_count(1)
        .color_attachments(color_slice);
    if !secondary_cmds.is_empty() {
        render_info = render_info.flags(vk::RenderingFlags::CONTENTS_SECONDARY_COMMAND_BUFFERS);
    }
    if let Some(ref di) = depth_info {
        render_info = render_info.depth_attachment(di);
    }
    let mut executed = 0u32;
    unsafe {
        vk.cmd_begin_rendering(cmd, &render_info);
        if !secondary_cmds.is_empty() {
            execute_secondary_cmds(vk, cmd, secondary_cmds);
            executed = secondary_cmds.len() as u32;
            state.invalidate_compute();
        }
        vk.cmd_end_rendering(cmd);
    }
    executed
}

/// Record a self-contained slice of compute/fill/copy/barrier passes on a worker thread into
/// a Vulkan Secondary Command Buffer (outside any RenderPass) for `vkCmdExecuteCommands`.
/// Returns `(secondary_cmd, bind_calls_saved, barriers_input, barriers_submitted)`.
pub fn record_parallel_secondary_slice(
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    secondary: CommandBufferHandle,
    passes: &[CompiledPassSubmit],
) -> Result<(CommandBufferHandle, u32, u32, u32)> {
    let cmd = vk_cmd(secondary);
    let inheritance = vk::CommandBufferInheritanceInfo::default();
    let begin_info = vk::CommandBufferBeginInfo::default()
        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)
        .inheritance_info(&inheritance);
    unsafe {
        device.device.begin_command_buffer(cmd, &begin_info)?;
    }
    let mut state = RecordState::default();
    let mut barriers_input = 0u32;
    let mut barriers_submitted = 0u32;
    for pass in passes {
        let (_, fold) = record_pass(device, bindless, cmd, &[], pass, &mut state);
        barriers_input += fold.input_barriers as u32;
        barriers_submitted += fold.output_barriers as u32;
    }
    unsafe {
        device.device.end_command_buffer(cmd)?;
    }
    Ok((
        secondary,
        state.bind_calls_saved,
        barriers_input,
        barriers_submitted,
    ))
}

/// Returns `(secondary_cmdbufs_executed, barrier_fold_stats)`.
pub(super) fn record_pass(
    device: &VulkanDevice,
    bindless: &BindlessHeap,
    cmd: vk::CommandBuffer,
    ev_bank: &[vk::Event],
    pass: &CompiledPassSubmit,
    state: &mut RecordState,
) -> (u32, BarrierFoldStats) {
    let vk = &device.device;
    let mut secondary_executed = 0u32;
    let mut fold_stats = BarrierFoldStats::default();
    let mut sync = |plan: &BarrierPlan, op, scratch: &mut Vec<vk::ImageMemoryBarrier2<'static>>| {
        let s = record_sync(&device.device, cmd, plan, op, scratch);
        fold_stats.input_barriers += s.input_barriers;
        fold_stats.output_barriers += s.output_barriers;
    };
    unsafe {
        match pass {
            CompiledPassSubmit::External {
                name,
                barriers,
                dispatch,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                record_external_pass(vk, bindless, cmd, name, dispatch, state);
            }
            CompiledPassSubmit::Acceleration {
                barriers, build, ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                let vk_build = build
                    .as_any()
                    .downcast_ref::<AccelerationBuild>()
                    .expect("Vulkan RHI received non-Vulkan AccelerationBuild");
                vk_build.record(device, cmd);
            }
            CompiledPassSubmit::BarrierOnly { barriers, .. } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
            }
            CompiledPassSubmit::SetSplitEvent {
                event_idx,
                barriers,
                ..
            } => {
                let ev = ev_bank[*event_idx as usize];
                sync(barriers, BarrierOp::Set(ev), &mut state.barrier_scratch);
            }
            CompiledPassSubmit::WaitSplitEvent {
                event_idx,
                barriers,
                ..
            } => {
                let ev = ev_bank[*event_idx as usize];
                sync(barriers, BarrierOp::Wait(ev), &mut state.barrier_scratch);
            }
            CompiledPassSubmit::ComputeDispatch {
                barriers,
                pipeline,
                push_constants,
                groups,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                record_compute_bind(
                    vk,
                    bindless,
                    cmd,
                    *pipeline,
                    push_constants.as_slice(),
                    state,
                );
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
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                record_compute_bind(
                    vk,
                    bindless,
                    cmd,
                    *pipeline,
                    push_constants.as_slice(),
                    state,
                );
                vk.cmd_dispatch_indirect(cmd, vk_buffer(*args_buffer), *args_offset);
            }
            CompiledPassSubmit::ParallelSecondary {
                barriers,
                barriers_input,
                barriers_submitted,
                secondary_cmds,
                bind_calls_saved,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                fold_stats.input_barriers += *barriers_input as usize;
                fold_stats.output_barriers += *barriers_submitted as usize;
                if !secondary_cmds.is_empty() {
                    execute_secondary_cmds(vk, cmd, secondary_cmds);
                    secondary_executed += secondary_cmds.len() as u32;
                    // Vulkan spec: secondary command buffers leave primary bind state undefined.
                    state.invalidate_compute();
                }
                state.bind_calls_saved += *bind_calls_saved;
            }
            CompiledPassSubmit::GraphicsSecondary {
                barriers,
                rendering,
                secondary_cmds,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                secondary_executed +=
                    record_graphics_secondary(vk, cmd, rendering, secondary_cmds, state);
            }
            CompiledPassSubmit::CopyImageToBuffer {
                barriers,
                src_image,
                src_layout,
                dst_buffer,
                extent,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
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
            CompiledPassSubmit::ClearColorImage {
                barriers,
                image,
                layout,
                color,
                base_mip,
                mip_count,
                base_layer,
                layer_count,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                let clear = vk::ClearColorValue { float32: *color };
                let range = [vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: *base_mip,
                    level_count: *mip_count,
                    base_array_layer: *base_layer,
                    layer_count: *layer_count,
                }];
                vk.cmd_clear_color_image(
                    cmd,
                    vk_image(*image),
                    vk_image_layout(*layout),
                    &clear,
                    &range,
                );
            }
            CompiledPassSubmit::FillBuffer {
                barriers,
                buffer,
                offset,
                size,
                value,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                vk.cmd_fill_buffer(cmd, vk_buffer(*buffer), *offset, *size, *value);
            }
            CompiledPassSubmit::CopyBuffer {
                barriers,
                src,
                src_offset,
                dst,
                dst_offset,
                size,
                ..
            } => {
                sync(barriers, BarrierOp::Pipeline, &mut state.barrier_scratch);
                let reg = [vk::BufferCopy {
                    src_offset: *src_offset,
                    dst_offset: *dst_offset,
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
    img_scratch: &mut Vec<vk::ImageMemoryBarrier2<'static>>,
) -> BarrierFoldStats {
    if plan.is_empty() {
        return BarrierFoldStats::default();
    }
    let (memory, stats) = build_vk_barriers_into(plan, img_scratch);
    let dep = vk::DependencyInfo::default()
        .memory_barriers(memory.as_slice())
        .image_memory_barriers(img_scratch);
    unsafe {
        match op {
            BarrierOp::Pipeline => device.cmd_pipeline_barrier2(cmd, &dep),
            BarrierOp::Set(event) => device.cmd_set_event2(cmd, event, &dep),
            BarrierOp::Wait(event) => device.cmd_wait_events2(cmd, &[event], &[dep]),
        }
    }
    stats
}
