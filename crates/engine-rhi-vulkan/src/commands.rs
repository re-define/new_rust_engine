use crate::device::{MAX_FRAMES_IN_FLIGHT, VulkanDevice};
use crate::resources::BindlessHeap;
use anyhow::Result;
use ash::vk;
use std::sync::{Arc, Mutex};

/// Per-Worker × Per-Frame-in-Flight lock-free Vulkan CommandPool matrix.
/// Worker `w` exclusively owns `pools[w][frame_slot]` during frame recording,
/// allowing parallel Vulkan Secondary Command Buffer recording with zero contention.
pub struct WorkerCommandPools {
    device: Arc<VulkanDevice>,
    pools: Vec<[vk::CommandPool; MAX_FRAMES_IN_FLIGHT]>,
    secondary_buffers: Vec<[Vec<vk::CommandBuffer>; MAX_FRAMES_IN_FLIGHT]>,
    overflow_buffers: Vec<[Mutex<Vec<vk::CommandBuffer>>; MAX_FRAMES_IN_FLIGHT]>,
    cursors: Vec<[std::sync::atomic::AtomicUsize; MAX_FRAMES_IN_FLIGHT]>,
}

impl WorkerCommandPools {
    pub fn new(device: Arc<VulkanDevice>, worker_slots: usize, queue_family: u32) -> Result<Self> {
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
                per_frame_bufs[slot] = unsafe { device.device.allocate_command_buffers(&alloc_info) }?;
            }
            pools.push(per_frame_pools);
            secondary_buffers.push(per_frame_bufs);
            overflow_buffers.push(std::array::from_fn(|_| Mutex::new(Vec::new())));
            cursors.push(std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)));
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
    pub fn acquire_secondary(&self, worker_index: usize, frame_slot: usize) -> Result<vk::CommandBuffer> {
        let slot = frame_slot % MAX_FRAMES_IN_FLIGHT;
        let w = worker_index % self.pools.len();
        let idx = self.cursors[w][slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let prealloc_len = self.secondary_buffers[w][slot].len();
        if idx < prealloc_len {
            Ok(self.secondary_buffers[w][slot][idx])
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
            Ok(ov[ov_idx])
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
    pub device: &'a ash::Device,
    pub cmd: vk::CommandBuffer,
    pub bindless: &'a BindlessHeap,
}

impl<'a> SecondaryRecorder<'a> {
    pub fn begin_dynamic_rendering(
        device: &'a ash::Device,
        bindless: &'a BindlessHeap,
        cmd: vk::CommandBuffer,
        color_formats: &[vk::Format],
        depth_format: vk::Format,
        extent: vk::Extent2D,
    ) -> Result<Self> {
        let mut rendering_inherit = vk::CommandBufferInheritanceRenderingInfo::default()
            .color_attachment_formats(color_formats)
            .depth_attachment_format(depth_format)
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);

        let inherit = vk::CommandBufferInheritanceInfo::default().push_next(&mut rendering_inherit);
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(
                vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT
                    | vk::CommandBufferUsageFlags::RENDER_PASS_CONTINUE,
            )
            .inheritance_info(&inherit);

        unsafe {
            device.begin_command_buffer(cmd, &begin)?;
            let viewport = vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: extent.width as f32,
                height: extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            };
            let scissor = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            };
            device.cmd_set_viewport(cmd, 0, &[viewport]);
            device.cmd_set_scissor(cmd, 0, &[scissor]);
            device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                bindless.pipeline_layout,
                0,
                &[bindless.set],
                &[],
            );
        }

        Ok(Self {
            device,
            cmd,
            bindless,
        })
    }

    pub fn bind_graphics_pipeline(&self, pipeline: vk::Pipeline) {
        unsafe {
            self.device
                .cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
        }
    }

    pub fn push_constants<T: bytemuck::Pod>(&self, data: &T) {
        let bytes = bytemuck::bytes_of(data);
        unsafe {
            self.device.cmd_push_constants(
                self.cmd,
                self.bindless.pipeline_layout,
                vk::ShaderStageFlags::ALL,
                0,
                bytes,
            );
        }
    }

    pub fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
        unsafe {
            self.device
                .cmd_draw(self.cmd, vertex_count, instance_count, first_vertex, first_instance);
        }
    }

    pub fn bind_index_buffer(&self, buffer: vk::Buffer, offset: u64, index_type: vk::IndexType) {
        unsafe {
            self.device
                .cmd_bind_index_buffer(self.cmd, buffer, offset, index_type);
        }
    }

    pub fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        unsafe {
            self.device.cmd_draw_indexed(
                self.cmd,
                index_count,
                instance_count,
                first_index,
                vertex_offset,
                first_instance,
            );
        }
    }

    /// GPU-driven indirect indexed draw consuming `VkDrawIndexedIndirectCommand` written by compute culling.
    pub fn draw_indexed_indirect(
        &self,
        buffer: vk::Buffer,
        offset: vk::DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        unsafe {
            self.device
                .cmd_draw_indexed_indirect(self.cmd, buffer, offset, draw_count, stride);
        }
    }

    /// GPU-driven `VK_EXT_mesh_shader` indirect mesh-task dispatch consuming `VkDrawMeshTasksIndirectCommandEXT`
    /// populated by BVH + Cluster DAG + Two-Pass Hi-Z occlusion culling!
    pub fn draw_mesh_tasks_indirect_ext(
        &self,
        mesh_fn: &ash::ext::mesh_shader::Device,
        buffer: vk::Buffer,
        offset: vk::DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        unsafe {
            mesh_fn.cmd_draw_mesh_tasks_indirect(self.cmd, buffer, offset, draw_count, stride);
        }
    }

    pub fn finish(self) -> Result<vk::CommandBuffer> {
        unsafe { self.device.end_command_buffer(self.cmd)? };
        Ok(self.cmd)
    }
}

/// RDG-computed per-subresource image barrier translated by RHI Thread into `vkCmdPipelineBarrier2`.
#[derive(Clone, Copy, Debug)]
pub struct ImageBarrierDesc {
    pub image: vk::Image,
    pub aspect: vk::ImageAspectFlags,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub src_stage: vk::PipelineStageFlags2,
    pub src_access: vk::AccessFlags2,
    pub dst_stage: vk::PipelineStageFlags2,
    pub dst_access: vk::AccessFlags2,
    pub old_layout: vk::ImageLayout,
    pub new_layout: vk::ImageLayout,
}

impl ImageBarrierDesc {
    #[allow(clippy::too_many_arguments)]
    pub fn full_range(
        image: vk::Image,
        aspect: vk::ImageAspectFlags,
        src_stage: vk::PipelineStageFlags2,
        src_access: vk::AccessFlags2,
        dst_stage: vk::PipelineStageFlags2,
        dst_access: vk::AccessFlags2,
        old_layout: vk::ImageLayout,
        new_layout: vk::ImageLayout,
    ) -> Self {
        Self {
            image,
            aspect,
            base_mip: 0,
            mip_count: vk::REMAINING_MIP_LEVELS,
            base_layer: 0,
            layer_count: vk::REMAINING_ARRAY_LAYERS,
            src_stage,
            src_access,
            dst_stage,
            dst_access,
            old_layout,
            new_layout,
        }
    }
}

/// Global memory barrier (e.g. Vulkan 1.3 `VK_IMAGE_CREATE_ALIAS_BIT` transient heap aliasing handoff).
#[derive(Clone, Copy, Debug)]
pub struct MemoryBarrierDesc {
    pub src_stage: vk::PipelineStageFlags2,
    pub src_access: vk::AccessFlags2,
    pub dst_stage: vk::PipelineStageFlags2,
    pub dst_access: vk::AccessFlags2,
}

#[derive(Clone, Copy, Debug)]
pub struct BufferBarrierDesc {
    pub buffer: vk::Buffer,
    pub offset: u64,
    pub size: u64,
    pub src_stage: vk::PipelineStageFlags2,
    pub src_access: vk::AccessFlags2,
    pub dst_stage: vk::PipelineStageFlags2,
    pub dst_access: vk::AccessFlags2,
}

#[derive(Clone, Debug, Default)]
pub struct BarrierPlan {
    pub memory_barriers: Vec<MemoryBarrierDesc>,
    pub image_barriers: Vec<ImageBarrierDesc>,
    pub buffer_barriers: Vec<BufferBarrierDesc>,
}

impl BarrierPlan {
    pub fn is_empty(&self) -> bool {
        self.memory_barriers.is_empty()
            && self.image_barriers.is_empty()
            && self.buffer_barriers.is_empty()
    }
}

/// Target hardware execution queue for an RDG-scheduled submission batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RhiQueueKind {
    Graphics,
    AsyncCompute,
}

/// Maximum GPU-only `VkEvent` slots per frame-in-flight for Vulkan 1.3 Split Barriers (`SetEvent2`/`WaitEvents2`).
pub const MAX_SPLIT_BARRIER_EVENTS: usize = 32;

#[derive(Clone, Copy)]
pub struct DynamicAttachmentDesc {
    pub view: vk::ImageView,
    pub layout: vk::ImageLayout,
    pub load_op: vk::AttachmentLoadOp,
    pub store_op: vk::AttachmentStoreOp,
    pub clear_value: vk::ClearValue,
}

#[derive(Clone)]
pub struct DynamicRenderingPassDesc {
    pub render_area: vk::Rect2D,
    pub color_attachments: Vec<DynamicAttachmentDesc>,
    pub depth_attachment: Option<DynamicAttachmentDesc>,
}

#[derive(Clone, Copy, Debug)]
pub struct StagingCopyCmd {
    pub src_buffer: vk::Buffer,
    pub src_offset: u64,
    pub dst_buffer: vk::Buffer,
    pub dst_offset: u64,
    pub size: u64,
}

/// One mip/sub-rect DMA copy region inside a `StagingImageCopyCmd`.
#[derive(Clone, Copy, Debug)]
pub struct StagingImageRegion {
    pub buffer_offset: u64,
    pub mip_level: u32,
    pub dst_offset: [i32; 3],
    pub extent: vk::Extent3D,
}

/// Non-blocking Dedicated Transfer Queue buffer-to-image DMA copy command (full BCn mip-chains
/// or SVT physical atlas tile patches), synchronized to Graphics via `transfer_timeline`!
#[derive(Clone, Debug)]
pub struct StagingImageCopyCmd {
    pub src_buffer: vk::Buffer,
    pub dst_image: vk::Image,
    pub mip_levels: u32,
    /// `UNDEFINED` for fresh textures, `SHADER_READ_ONLY_OPTIMAL` for persistent SVT atlas patches.
    pub old_layout: vk::ImageLayout,
    pub regions: Vec<StagingImageRegion>,
}

pub enum CompiledPassSubmit {
    /// Dynamic Rendering pass whose draws were recorded in parallel by Task Workers
    /// into Vulkan Secondary Command Buffers and stitched via `vkCmdExecuteCommands`.
    GraphicsSecondary {
        name: &'static str,
        barriers: BarrierPlan,
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<vk::CommandBuffer>,
    },
    /// Compute pass executed directly on Primary Command Buffer (Bindless + Push Constants).
    ComputeDispatch {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        groups: [u32; 3],
    },
    /// GPU-driven indirect compute pass (`vkCmdDispatchIndirect`) for level-by-level BVH & Cluster DAG culling!
    ComputeDispatchIndirect {
        name: &'static str,
        barriers: BarrierPlan,
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        args_buffer: vk::Buffer,
        args_offset: vk::DeviceSize,
    },
    /// Image-to-buffer copy (used for offscreen video capture / GPU feedback readback).
    CopyImageToBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src_image: vk::Image,
        src_layout: vk::ImageLayout,
        dst_buffer: vk::Buffer,
        extent: vk::Extent3D,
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
        buffer: vk::Buffer,
        value: u32,
    },
    /// GPU-side buffer-to-buffer DMA copy (`vkCmdCopyBuffer`) for zero-stall `GpuOnly -> GpuToCpu` readback.
    CopyBuffer {
        name: &'static str,
        barriers: BarrierPlan,
        src: vk::Buffer,
        dst: vk::Buffer,
        size: vk::DeviceSize,
    },
    /// Vulkan 1.3 Split Barrier begin (`vkCmdSetEvent2`, GPU-only `VkEvent`) placed at Producer Epilogue!
    SetSplitEvent {
        name: &'static str,
        event_idx: u32,
        barriers: BarrierPlan,
    },
    /// Vulkan 1.3 Split Barrier end (`vkCmdWaitEvents2`, GPU-only `VkEvent`) placed at Consumer Prologue!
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
    /// `(batch_index, wait_stage)` on the opposite hardware queue that this batch must wait for!
    pub wait_batches: Vec<(usize, vk::PipelineStageFlags2)>,
    /// True when a later batch on the opposite queue depends on this batch's timeline signal.
    pub needs_signal: bool,
    /// Number of Vulkan 1.3 GPU-only split barrier events (`0..MAX_SPLIT_BARRIER_EVENTS`) used in this batch.
    pub used_split_events: u32,
}

/// Complete frame execution packet sent from Render Thread to RHI Thread.
pub struct RhiFramePacket {
    pub frame_index: u64,
    pub transfer_copies: Vec<StagingCopyCmd>,
    pub image_copies: Vec<StagingImageCopyCmd>,
    /// Multi-queue RDG Fork/Join submission batches (`Graphics` || `AsyncCompute`).
    pub batches: Vec<RhiSubmitBatch>,
    /// Optional LDR image (`TRANSFER_SRC_OPTIMAL`) to blit into the active `VulkanSwapchain` and present.
    pub present_blit_src: Option<(vk::Image, vk::Extent2D)>,
}
