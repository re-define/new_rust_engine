//! Vulkan implementations of `RenderEncoder` (`SecondaryRecorder`) and `ImmediateEncoder`.

use crate::convert::{
    build_vk_barriers, from_vk_cmd, vk_buffer, vk_cmd, vk_extent2d, vk_extent3d, vk_format,
    vk_image, vk_image_aspect, vk_image_layout, vk_index_type, vk_pipeline, vk_pipeline_layout,
    vk_shader_stage,
};
use crate::device::VulkanDevice;
use crate::resources::BindlessHeap;
use anyhow::Result;
use ash::vk;
use engine_rhi::{
    BarrierPlan, BufferCopy, BufferHandle, BufferImageCopy, CommandBufferHandle, DeviceSize,
    Extent2D, Format, ImageHandle, ImageLayout, ImmediateEncoder, IndexType, PipelineHandle,
    PipelineLayoutHandle, RenderEncoder, ShaderStage,
};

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

    fn draw_indirect(&self, buffer: BufferHandle, offset: DeviceSize, draw_count: u32, stride: u32) {
        unsafe {
            self.device.device.cmd_draw_indirect(
                self.cmd,
                vk_buffer(buffer),
                offset,
                draw_count,
                stride,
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

    pub fn push_constants<T: bytemuck::Pod>(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        data: &T,
    ) {
        ImmediateEncoder::push_constants(self, layout, stages, offset, data);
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
        let (memory, images) = build_vk_barriers(plan);
        let dep = vk::DependencyInfo::default()
            .memory_barriers(&memory)
            .image_memory_barriers(&images);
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
