use crate::convert::{
    build_vk_barriers, from_vk_cmd, vk_buffer, vk_cmd, vk_descriptor_set, vk_extent2d, vk_extent3d,
    vk_format, vk_image, vk_image_aspect, vk_image_layout, vk_index_type, vk_pipeline,
    vk_pipeline_layout, vk_shader_stage,
};
use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::resources::BindlessHeap;
use anyhow::Result;
use ash::vk;
pub use engine_rhi::{
    BarrierPlan, BufferBarrierDesc, DynamicAttachmentDesc, DynamicRenderingPassDesc,
    ExternalDispatch, ExternalKernel, ImageBarrierDesc, MAX_SPLIT_BARRIER_EVENTS,
    MemoryBarrierDesc, RhiQueueKind, StagingCopyCmd, StagingImageCopyCmd, StagingImageRegion,
};
use engine_rhi::{
    BufferCopy, BufferHandle, BufferImageCopy, CommandBufferHandle, DescriptorSetHandle,
    DeviceSize, Extent2D, Extent3D, Format, ImageHandle, ImageLayout, ImageViewHandle,
    ImmediateEncoder, IndexType, PipelineHandle, PipelineLayoutHandle, RenderEncoder, ShaderStage,
    StageFlags,
};
use std::sync::{Arc, Mutex};

/// Per-Worker × Per-Frame-in-Flight lock-free Vulkan CommandPool matrix.
/// Worker `w` exclusively owns `pools[w][frame_slot]` during frame recording,
/// allowing parallel Secondary Command Buffer recording with zero contention.
pub struct WorkerCommandPools {
    device: Arc<VulkanDevice>,
    pools: Vec<[vk::CommandPool; MAX_FRAMES_IN_FLIGHT]>,
    secondary_buffers: Vec<[Vec<vk::CommandBuffer>; MAX_FRAMES_IN_FLIGHT]>,
    overflow_buffers: Vec<[Mutex<Vec<vk::CommandBuffer>>; MAX_FRAMES_IN_FLIGHT]>,
    cursors: Vec<[std::sync::atomic::AtomicUsize; MAX_FRAMES_IN_FLIGHT]>,
}

impl WorkerCommandPools {
    pub fn new(device: Arc<VulkanDevice>, worker_slots: usize, queue_family: u32) -> Result<Self> {
        anyhow::ensure!(
            worker_slots > 0,
            "command pools require at least one worker"
        );
        let mut pools = Vec::with_capacity(worker_slots);
        let mut secondary_buffers = Vec::with_capacity(worker_slots);
        let mut overflow_buffers = Vec::with_capacity(worker_slots);
        let mut cursors = Vec::with_capacity(worker_slots);

        for _ in 0..worker_slots {
            let mut per_frame_pools = [vk::CommandPool::null(); MAX_FRAMES_IN_FLIGHT];
            let mut per_frame_bufs: [Vec<vk::CommandBuffer>; MAX_FRAMES_IN_FLIGHT] =
                std::array::from_fn(|_| Vec::new());
            for slot in 0..MAX_FRAMES_IN_FLIGHT {
                let info = vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family)
                    .flags(vk::CommandPoolCreateFlags::TRANSIENT);
                let pool = unsafe { device.device.create_command_pool(&info, None) }?;
                per_frame_pools[slot] = pool;
                // Pre-allocate 8 secondary command buffers per worker per frame slot
                let alloc_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::SECONDARY)
                    .command_buffer_count(8);
                per_frame_bufs[slot] =
                    unsafe { device.device.allocate_command_buffers(&alloc_info) }?;
            }
            pools.push(per_frame_pools);
            secondary_buffers.push(per_frame_bufs);
            overflow_buffers.push(std::array::from_fn(|_| Mutex::new(Vec::new())));
            cursors.push(std::array::from_fn(|_| {
                std::sync::atomic::AtomicUsize::new(0)
            }));
        }

        Ok(Self {
            device,
            pools,
            secondary_buffers,
            overflow_buffers,
            cursors,
        })
    }

    /// Reset all worker pools for `frame_slot` after its GPU timeline has completed.
    pub fn reset_frame_slot(&self, frame_slot: usize) -> Result<()> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        for w in 0..self.pools.len() {
            unsafe {
                self.device
                    .device
                    .reset_command_pool(self.pools[w][slot], vk::CommandPoolResetFlags::empty())?;
            }
            self.cursors[w][slot].store(0, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    /// Checkout a Secondary Command Buffer belonging exclusively to `worker_index`,
    /// caching any dynamically allocated overflow buffers for reuse on subsequent frames.
    pub fn acquire_secondary(
        &self,
        worker_index: usize,
        frame_slot: usize,
    ) -> Result<CommandBufferHandle> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        anyhow::ensure!(
            worker_index < self.pools.len(),
            "invalid command pool worker {worker_index}"
        );
        let w = worker_index;
        let idx = self.cursors[w][slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let prealloc_len = self.secondary_buffers[w][slot].len();
        if idx < prealloc_len {
            Ok(from_vk_cmd(self.secondary_buffers[w][slot][idx]))
        } else {
            let ov_idx = idx - prealloc_len;
            let mut ov = self.overflow_buffers[w][slot].lock().unwrap();
            while ov.len() <= ov_idx {
                let alloc_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.pools[w][slot])
                    .level(vk::CommandBufferLevel::SECONDARY)
                    .command_buffer_count(4);
                let batch = unsafe { self.device.device.allocate_command_buffers(&alloc_info) }?;
                ov.extend(batch);
            }
            Ok(from_vk_cmd(ov[ov_idx]))
        }
    }
}

impl Drop for WorkerCommandPools {
    fn drop(&mut self) {
        for per_frame in &self.pools {
            for &pool in per_frame {
                if pool != vk::CommandPool::null() {
                    unsafe { self.device.device.destroy_command_pool(pool, None) };
                }
            }
        }
    }
}

/// Safe ergonomic wrapper given to Task Workers for direct Vulkan 1.3 Secondary Command Buffer
/// recording using `VK_KHR_dynamic_rendering` inheritance (zero `VkRenderPass` objects!).
pub struct SecondaryRecorder<'a> {
    device: &'a VulkanDevice,
    cmd: vk::CommandBuffer,
    bindless: &'a BindlessHeap,
}

impl<'a> SecondaryRecorder<'a> {
    pub fn begin_dynamic_rendering(
        device: &'a VulkanDevice,
        bindless: &'a BindlessHeap,
        cmd_handle: CommandBufferHandle,
        color_formats: &[Format],
        depth_format: Format,
        extent: Extent2D,
    ) -> Result<Self> {
        let cmd = vk_cmd(cmd_handle);
        let vk_colors: Vec<vk::Format> = color_formats.iter().copied().map(vk_format).collect();
        let vk_ext = vk_extent2d(extent);
        let mut rendering_inherit = vk::CommandBufferInheritanceRenderingInfo::default()
            .color_attachment_formats(&vk_colors)
            .depth_attachment_format(vk_format(depth_format))
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);

        let inherit = vk::CommandBufferInheritanceInfo::default().push_next(&mut rendering_inherit);
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(
                vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT
                    | vk::CommandBufferUsageFlags::RENDER_PASS_CONTINUE,
            )
            .inheritance_info(&inherit);

        unsafe {
            device.device.begin_command_buffer(cmd, &begin)?;
            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: vk_ext.width as f32,
                height: vk_ext.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let scissor = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: vk_ext,
            };
            device.device.cmd_set_viewport(cmd, 0, &[viewport]);
            device.device.cmd_set_scissor(cmd, 0, &[scissor]);
            device.device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                bindless.vk_pipeline_layout,
                0,
                &[bindless.vk_set],
                &[],
            );
        }

        Ok(Self {
            device,
            cmd,
            bindless,
        })
    }

    pub fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        RenderEncoder::bind_graphics_pipeline(self, pipeline);
    }

    pub fn push_constants<T: bytemuck::Pod>(&self, data: &T) {
        RenderEncoder::push_constants(self, data);
    }

    pub fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType) {
        RenderEncoder::bind_index_buffer(self, buffer, offset, index_type);
    }

    pub fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        RenderEncoder::draw_indexed_indirect(self, buffer, offset, draw_count, stride);
    }

    pub fn draw_indexed_indirect_count(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        count_buffer: BufferHandle,
        count_offset: DeviceSize,
        max_draw_count: u32,
        stride: u32,
    ) {
        RenderEncoder::draw_indexed_indirect_count(
            self,
            buffer,
            offset,
            count_buffer,
            count_offset,
            max_draw_count,
            stride,
        );
    }

    pub fn supports_draw_indirect_count(&self) -> bool {
        RenderEncoder::supports_draw_indirect_count(self)
    }

    pub fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        RenderEncoder::draw_mesh_tasks_indirect(self, buffer, offset, draw_count, stride);
    }

    pub fn supports_mesh_tasks(&self) -> bool {
        RenderEncoder::supports_mesh_tasks(self)
    }

    pub fn finish(self) -> Result<CommandBufferHandle> {
        unsafe { self.device.device.end_command_buffer(self.cmd)? };
        Ok(from_vk_cmd(self.cmd))
    }
}

impl RenderEncoder for SecondaryRecorder<'_> {
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        unsafe {
            self.device.device.cmd_bind_pipeline(
                self.cmd,
                vk::PipelineBindPoint::GRAPHICS,
                vk_pipeline(pipeline),
            );
        }
    }

    fn push_constants_bytes(&self, bytes: &[u8]) {
        unsafe {
            self.device.device.cmd_push_constants(
                self.cmd,
                self.bindless.vk_pipeline_layout,
                vk::ShaderStageFlags::ALL,
                0,
                bytes,
            );
        }
    }

    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType) {
        unsafe {
            self.device.device.cmd_bind_index_buffer(
                self.cmd,
                vk_buffer(buffer),
                offset,
                vk_index_type(index_type),
            );
        }
    }

    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
        unsafe {
            self.device.device.cmd_draw(
                self.cmd,
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            );
        }
    }

    fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        unsafe {
            self.device.device.cmd_draw_indexed(
                self.cmd,
                index_count,
                instance_count,
                first_index,
                vertex_offset,
                first_instance,
            );
        }
    }

    fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        unsafe {
            self.device.device.cmd_draw_indexed_indirect(
                self.cmd,
                vk_buffer(buffer),
                offset,
                draw_count,
                stride,
            );
        }
    }

    fn draw_indexed_indirect_count(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        count_buffer: BufferHandle,
        count_offset: DeviceSize,
        max_draw_count: u32,
        stride: u32,
    ) {
        if self.device.supports_draw_indirect_count {
            unsafe {
                self.device.device.cmd_draw_indexed_indirect_count(
                    self.cmd,
                    vk_buffer(buffer),
                    offset,
                    vk_buffer(count_buffer),
                    count_offset,
                    max_draw_count,
                    stride,
                );
            }
        } else {
            self.draw_indexed_indirect(buffer, offset, max_draw_count, stride);
        }
    }

    fn supports_draw_indirect_count(&self) -> bool {
        self.device.supports_draw_indirect_count
    }

    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        if let Some(mesh_fn) = self.device.mesh_shader_fn.as_ref() {
            unsafe {
                mesh_fn.cmd_draw_mesh_tasks_indirect(
                    self.cmd,
                    vk_buffer(buffer),
                    offset,
                    draw_count,
                    stride,
                );
            }
        }
    }

    fn supports_mesh_tasks(&self) -> bool {
        self.device.mesh_shader_fn.is_some()
    }
}

/// Backend-agnostic encoder passed to `VulkanDevice::immediate_submit` and `immediate_transfer_submit`.
pub struct VulkanImmediateEncoder<'a> {
    device: &'a ash::Device,
    cmd: vk::CommandBuffer,
}

impl<'a> VulkanImmediateEncoder<'a> {
    pub(crate) fn new(device: &'a ash::Device, cmd: vk::CommandBuffer) -> Self {
        Self { device, cmd }
    }

    pub fn pipeline_barrier(&self, plan: &BarrierPlan) {
        ImmediateEncoder::pipeline_barrier(self, plan);
    }

    pub fn copy_buffer(&self, src: BufferHandle, dst: BufferHandle, regions: &[BufferCopy]) {
        ImmediateEncoder::copy_buffer(self, src, dst, regions);
    }

    pub fn fill_buffer(&self, buffer: BufferHandle, offset: u64, size: u64, value: u32) {
        ImmediateEncoder::fill_buffer(self, buffer, offset, size, value);
    }

    pub fn copy_buffer_to_image(
        &self,
        src_buffer: BufferHandle,
        dst_image: ImageHandle,
        dst_layout: ImageLayout,
        regions: &[BufferImageCopy],
    ) {
        ImmediateEncoder::copy_buffer_to_image(self, src_buffer, dst_image, dst_layout, regions);
    }

    pub fn bind_compute_pipeline(&self, pipeline: PipelineHandle) {
        ImmediateEncoder::bind_compute_pipeline(self, pipeline);
    }

    pub fn bind_compute_descriptors(&self, layout: PipelineLayoutHandle, set: DescriptorSetHandle) {
        ImmediateEncoder::bind_compute_descriptors(self, layout, set);
    }

    pub fn push_constants<T: bytemuck::Pod>(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        data: &T,
    ) {
        ImmediateEncoder::push_constants(self, layout, stages, offset, data);
    }

    pub fn push_constants_bytes(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: &[u8],
    ) {
        ImmediateEncoder::push_constants_bytes(self, layout, stages, offset, bytes);
    }

    pub fn dispatch(&self, x: u32, y: u32, z: u32) {
        ImmediateEncoder::dispatch(self, x, y, z);
    }
}

impl ImmediateEncoder for VulkanImmediateEncoder<'_> {
    fn pipeline_barrier(&self, plan: &BarrierPlan) {
        if plan.is_empty() {
            return;
        }
        let (memory, images, buffers) = build_vk_barriers(plan);
        let dep = vk::DependencyInfo::default()
            .memory_barriers(&memory)
            .image_memory_barriers(&images)
            .buffer_memory_barriers(&buffers);
        unsafe { self.device.cmd_pipeline_barrier2(self.cmd, &dep) };
    }

    fn copy_buffer(&self, src: BufferHandle, dst: BufferHandle, regions: &[BufferCopy]) {
        let vk_regions: Vec<vk::BufferCopy> = regions
            .iter()
            .map(|r| vk::BufferCopy {
                src_offset: r.src_offset,
                dst_offset: r.dst_offset,
                size: r.size,
            })
            .collect();
        unsafe {
            self.device
                .cmd_copy_buffer(self.cmd, vk_buffer(src), vk_buffer(dst), &vk_regions);
        }
    }

    fn fill_buffer(&self, buffer: BufferHandle, offset: u64, size: u64, value: u32) {
        unsafe {
            self.device
                .cmd_fill_buffer(self.cmd, vk_buffer(buffer), offset, size, value);
        }
    }

    fn copy_buffer_to_image(
        &self,
        src_buffer: BufferHandle,
        dst_image: ImageHandle,
        dst_layout: ImageLayout,
        regions: &[BufferImageCopy],
    ) {
        let vk_regions: Vec<vk::BufferImageCopy> = regions
            .iter()
            .map(|r| {
                vk::BufferImageCopy::default()
                    .buffer_offset(r.buffer_offset)
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk_image_aspect(r.aspect),
                        mip_level: r.mip_level,
                        base_array_layer: r.base_array_layer,
                        layer_count: r.layer_count,
                    })
                    .image_offset(vk::Offset3D {
                        x: r.offset.x,
                        y: r.offset.y,
                        z: r.offset.z,
                    })
                    .image_extent(vk_extent3d(r.extent))
            })
            .collect();
        unsafe {
            self.device.cmd_copy_buffer_to_image(
                self.cmd,
                vk_buffer(src_buffer),
                vk_image(dst_image),
                vk_image_layout(dst_layout),
                &vk_regions,
            );
        }
    }

    fn bind_compute_pipeline(&self, pipeline: PipelineHandle) {
        unsafe {
            self.device.cmd_bind_pipeline(
                self.cmd,
                vk::PipelineBindPoint::COMPUTE,
                vk_pipeline(pipeline),
            );
        }
    }

    fn bind_compute_descriptors(&self, layout: PipelineLayoutHandle, set: DescriptorSetHandle) {
        unsafe {
            self.device.cmd_bind_descriptor_sets(
                self.cmd,
                vk::PipelineBindPoint::COMPUTE,
                vk_pipeline_layout(layout),
                0,
                &[vk_descriptor_set(set)],
                &[],
            );
        }
    }

    fn push_constants_bytes(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: &[u8],
    ) {
        unsafe {
            self.device.cmd_push_constants(
                self.cmd,
                vk_pipeline_layout(layout),
                vk_shader_stage(stages),
                offset,
                bytes,
            );
        }
    }

    fn dispatch(&self, x: u32, y: u32, z: u32) {
        unsafe { self.device.cmd_dispatch(self.cmd, x, y, z) };
    }
}

pub enum CompiledPassSubmit {
    External {
        name: &'static str,
        barriers: BarrierPlan,
        images: Vec<(ImageHandle, ImageViewHandle, bool)>,
        dispatch: ExternalDispatch,
    },
    Acceleration {
        name: &'static str,
        barriers: BarrierPlan,
        build: crate::mega::AccelerationBuild,
    },
    /// Dynamic Rendering pass whose draws were recorded in parallel by Task Workers
    /// into Secondary Command Buffers and stitched via `vkCmdExecuteCommands`.
    GraphicsSecondary {
        // Preserve all logical names when RDG folds draws into one rendering scope.
        name: std::borrow::Cow<'static, str>,
        barriers: BarrierPlan,
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<CommandBufferHandle>,
    },
    /// Compute pass executed directly on Primary Command Buffer (Bindless + Push Constants).
    ComputeDispatch {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: Vec<u8>,
        groups: [u32; 3],
    },
    /// GPU-driven indirect compute pass (`vkCmdDispatchIndirect`) for level-by-level BVH & Cluster DAG culling!
    ComputeDispatchIndirect {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: PipelineHandle,
        push_constants: Vec<u8>,
        args_buffer: BufferHandle,
        args_offset: DeviceSize,
    },
    /// Image-to-buffer copy (used for offscreen video capture / GPU feedback readback).
    CopyImageToBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src_image: ImageHandle,
        src_layout: ImageLayout,
        dst_buffer: BufferHandle,
        extent: Extent3D,
    },
    /// Standalone transition / synchronization barrier (e.g. before swapchain present).
    BarrierOnly {
        name: &'static str,
        barriers: BarrierPlan,
    },
    /// GPU-side fast buffer fill (`vkCmdFillBuffer`) for zeroing `GpuOnly` atomic counters/args.
    FillBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        buffer: BufferHandle,
        value: u32,
    },
    /// GPU-side buffer-to-buffer DMA copy (`vkCmdCopyBuffer`) for zero-stall `GpuOnly -> GpuToCpu` readback.
    CopyBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src: BufferHandle,
        dst: BufferHandle,
        size: DeviceSize,
    },
    /// Split Barrier begin (`vkCmdSetEvent2`, GPU-only `VkEvent`) placed at Producer Epilogue.
    SetSplitEvent {
        name: &'static str,
        event_idx: u32,
        barriers: BarrierPlan,
    },
    /// Split Barrier end (`vkCmdWaitEvents2`, GPU-only `VkEvent`) placed at Consumer Prologue.
    WaitSplitEvent {
        name: &'static str,
        event_idx: u32,
        barriers: BarrierPlan,
    },
}

/// One GPU hardware queue submission batch produced by the RDG Async Compute Fork/Join scheduler.
pub struct RhiSubmitBatch {
    pub queue: RhiQueueKind,
    pub passes: Vec<CompiledPassSubmit>,
    /// `(batch_index, wait_stage)` on the opposite hardware queue that this batch must wait for.
    pub wait_batches: Vec<(usize, StageFlags)>,
    /// True when a later batch on the opposite queue depends on this batch's timeline signal.
    pub needs_signal: bool,
    /// Number of GPU-only split barrier events (`0..MAX_SPLIT_BARRIER_EVENTS`) used in this batch.
    pub used_split_events: u32,
}

/// Complete frame execution packet sent from Render Thread to RHI Thread.
pub struct RhiFramePacket {
    pub resources: Option<Box<crate::ResourceFrame>>,
    pub frame_index: u64,
    pub transfer_copies: Vec<StagingCopyCmd>,
    pub image_copies: Vec<StagingImageCopyCmd>,
    /// Multi-queue RDG Fork/Join submission batches (`Graphics` || `AsyncCompute`).
    pub batches: Vec<RhiSubmitBatch>,
    /// Optional LDR image (`TransferSrcOptimal`) to blit into the active `VulkanSwapchain` and present.
    pub present_blit_src: Option<(ImageHandle, Extent2D)>,
}

impl RhiFramePacket {
    /// Check references before reserving a timeline value. Ensure the final graphics
    /// signal covers the last compute submission even for a compute-only packet.
    pub(crate) fn prepare_submission(&mut self) -> Result<()> {
        let mut pending_compute = None;
        let mut signaled = Vec::new();
        for (i, batch) in self.batches.iter().enumerate() {
            for &(source, _) in &batch.wait_batches {
                anyhow::ensure!(
                    source < i && self.batches[source].needs_signal,
                    "batch {i} waits on invalid producer {source}"
                );
                if batch.queue == RhiQueueKind::Graphics && pending_compute == Some(source) {
                    pending_compute = None;
                }
            }
            if batch.queue == RhiQueueKind::AsyncCompute {
                pending_compute = Some(i);
            }
            anyhow::ensure!(
                batch.used_split_events as usize <= batch.passes.len(),
                "invalid event count in batch {i}"
            );
            signaled.clear();
            signaled.resize(batch.used_split_events as usize, false);
            for pass in &batch.passes {
                match pass {
                    CompiledPassSubmit::External {
                        name,
                        images,
                        dispatch,
                        ..
                    } => {
                        anyhow::ensure!(
                            batch.queue == RhiQueueKind::Graphics,
                            "{name} needs a graphics primary command buffer"
                        );
                        anyhow::ensure!(
                            images.iter().any(|(_, _, write)| *write)
                                && !dispatch.fallback_pipeline.is_null()
                                && !dispatch.groups.contains(&0),
                            "{name} needs a declared output and a valid fallback dispatch"
                        );
                    }
                    CompiledPassSubmit::SetSplitEvent { event_idx, .. } => {
                        let slot = signaled.get_mut(*event_idx as usize).ok_or_else(|| {
                            anyhow::anyhow!("invalid event {event_idx} in batch {i}")
                        })?;
                        anyhow::ensure!(!*slot, "event {event_idx} set twice in batch {i}");
                        *slot = true;
                    }
                    CompiledPassSubmit::WaitSplitEvent { event_idx, .. } => {
                        anyhow::ensure!(
                            signaled.get(*event_idx as usize) == Some(&true),
                            "wait before set on event {event_idx} in batch {i}"
                        );
                    }
                    _ => {}
                }
            }
        }
        if self
            .batches
            .last()
            .is_none_or(|b| b.queue != RhiQueueKind::Graphics)
        {
            self.batches.push(RhiSubmitBatch {
                queue: RhiQueueKind::Graphics,
                passes: vec![],
                wait_batches: vec![],
                needs_signal: false,
                used_split_events: 0,
            });
        }
        if let Some(i) = pending_compute {
            self.batches[i].needs_signal = true;
            self.batches
                .last_mut()
                .unwrap()
                .wait_batches
                .push((i, StageFlags::ALL_COMMANDS));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compute_packet() -> RhiFramePacket {
        RhiFramePacket {
            resources: None,
            frame_index: 1,
            transfer_copies: vec![],
            image_copies: vec![],
            present_blit_src: None,
            batches: vec![RhiSubmitBatch {
                queue: RhiQueueKind::AsyncCompute,
                passes: vec![],
                wait_batches: vec![],
                needs_signal: false,
                used_split_events: 0,
            }],
        }
    }

    #[test]
    fn compute_tail_is_joined_once() {
        let mut packet = compute_packet();
        packet.prepare_submission().unwrap();
        packet.prepare_submission().unwrap();
        assert_eq!(packet.batches.len(), 2);
        assert!(packet.batches[0].needs_signal);
        assert_eq!(
            packet.batches[1].wait_batches,
            [(0, StageFlags::ALL_COMMANDS)]
        );
    }

    #[test]
    fn external_evaluation_requires_a_graphics_primary_and_fallback() {
        struct Kernel;
        impl ExternalKernel for Kernel {
            unsafe fn record(&self, _: CommandBufferHandle) -> anyhow::Result<()> {
                unreachable!("submission validation must not invoke a provider")
            }
        }
        let mut packet = compute_packet();
        let pass = |write, groups| CompiledPassSubmit::External {
            name: "Provider",
            barriers: BarrierPlan::default(),
            images: vec![(
                ImageHandle::from_raw(1),
                ImageViewHandle::from_raw(2),
                write,
            )],
            dispatch: ExternalDispatch {
                kernel: Box::new(Kernel),
                fallback_pipeline: PipelineHandle::from_raw(3),
                fallback_push: vec![],
                groups,
            },
        };
        packet.batches[0].passes.push(pass(true, [1; 3]));
        assert!(packet.prepare_submission().is_err());
        packet.batches[0].queue = RhiQueueKind::Graphics;
        packet.batches[0].passes[0] = pass(false, [1; 3]);
        assert!(packet.prepare_submission().is_err());
        packet.batches[0].passes[0] = pass(true, [1, 0, 1]);
        assert!(packet.prepare_submission().is_err());
        packet.batches[0].passes[0] = pass(true, [1; 3]);
        packet.prepare_submission().unwrap();
    }

    #[test]
    fn rejects_invalid_dependencies_and_events() {
        let mut packet = compute_packet();
        let batch = &mut packet.batches[0];
        batch.wait_batches.push((0, StageFlags::ALL_COMMANDS));
        assert!(packet.prepare_submission().is_err());
        let batch = &mut packet.batches[0];
        batch.wait_batches.clear();
        batch.used_split_events = 1;
        batch.passes.push(CompiledPassSubmit::WaitSplitEvent {
            name: "invalid",
            event_idx: 0,
            barriers: BarrierPlan::default(),
        });
        assert!(packet.prepare_submission().is_err());
    }
}
