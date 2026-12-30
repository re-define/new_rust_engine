//! Opaque secondary graphics command encoder and parallel depth-batch recording on [`RenderContext`].

use super::RenderContext;
use crate::gpu_scene::DrawBatch;
use anyhow::Result;
use engine_rhi::{
    BufferHandle, CommandBufferHandle, DeviceSize, Extent2D, Format, IndexType, PipelineHandle,
    Rect2D, RenderEncoder,
};
use engine_rhi_vulkan::SecondaryRecorder;

impl RenderContext<'_> {
    #[inline]
    pub fn frame_slot(&self) -> usize {
        self.frame_slot
    }

    pub fn begin_secondary(
        &self,
        worker: usize,
        depth_format: Format,
        extent: Extent2D,
    ) -> Result<SecondaryRenderEncoder<'_>> {
        self.begin_color_secondary(worker, &[], depth_format, extent)
    }

    pub fn begin_color_secondary(
        &self,
        worker: usize,
        color_formats: &[Format],
        depth_format: Format,
        extent: Extent2D,
    ) -> Result<SecondaryRenderEncoder<'_>> {
        let cmd = self.cmd_pools.acquire_secondary(worker, self.frame_slot)?;
        SecondaryRecorder::begin_dynamic_rendering(
            &self.gpu_scene.shared.device,
            &self.gpu_scene.shared.bindless,
            cmd,
            color_formats,
            depth_format,
            extent,
        )
        .map(SecondaryRenderEncoder)
    }

    /// Preserve draw order across workers. A failed chunk invalidates the entire pass.
    pub fn record_depth_batches(
        &self,
        batches: &[DrawBatch],
        format: Format,
        extent: Extent2D,
        pipeline: PipelineHandle,
        draw: impl Fn(&SecondaryRenderEncoder<'_>, &DrawBatch) + Sync,
    ) -> Result<Vec<CommandBufferHandle>> {
        self.record_depth_batches_with_pipeline(batches, format, extent, |_| pipeline, draw)
    }

    /// Preserve draw order across workers while selecting a per-batch graphics pipeline
    /// (e.g., single-sided `CullMode::Back` vs two-sided `CullMode::None`) with state-change dedup.
    pub fn record_depth_batches_with_pipeline(
        &self,
        batches: &[DrawBatch],
        format: Format,
        extent: Extent2D,
        pipeline_for: impl Fn(&DrawBatch) -> PipelineHandle + Sync,
        draw: impl Fn(&SecondaryRenderEncoder<'_>, &DrawBatch) + Sync,
    ) -> Result<Vec<CommandBufferHandle>> {
        self.workers.try_map_chunks_with_priority(
            engine_jobs::JobPriority::High,
            batches,
            |chunk, ctx| {
                let rec = self.begin_secondary(ctx.worker_index, format, extent)?;
                let mut bound = PipelineHandle::null();
                for batch in chunk {
                    let target = pipeline_for(batch);
                    if target != bound {
                        rec.bind_graphics_pipeline(target);
                        bound = target;
                    }
                    draw(&rec, batch);
                }
                rec.finish()
            },
        )
    }
}

/// Opaque secondary graphics command encoder returned by [`RenderContext::begin_secondary`]
/// and [`RenderContext::begin_color_secondary`]. Exposes only backend-agnostic
/// [`engine_rhi::RenderEncoder`] methods so `render-*` crates never observe Vulkan recorders.
pub struct SecondaryRenderEncoder<'a>(SecondaryRecorder<'a>);

impl SecondaryRenderEncoder<'_> {
    #[inline]
    pub fn finish(self) -> Result<CommandBufferHandle> {
        self.0.finish()
    }
}

impl RenderEncoder for SecondaryRenderEncoder<'_> {
    #[inline]
    fn set_viewport_scissor(&self, rect: Rect2D) {
        self.0.set_viewport_scissor(rect);
    }
    #[inline]
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        self.0.bind_graphics_pipeline(pipeline);
    }
    #[inline]
    fn push_constants_bytes(&self, bytes: &[u8]) {
        self.0.push_constants_bytes(bytes);
    }
    #[inline]
    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType) {
        self.0.bind_index_buffer(buffer, offset, index_type);
    }
    #[inline]
    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
        self.0
            .draw(vertex_count, instance_count, first_vertex, first_instance);
    }
    #[inline]
    fn draw_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0.draw_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        self.0.draw_indexed(
            index_count,
            instance_count,
            first_index,
            vertex_offset,
            first_instance,
        );
    }
    #[inline]
    fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0
            .draw_indexed_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.0
            .draw_mesh_tasks_indirect(buffer, offset, draw_count, stride);
    }
    #[inline]
    fn supports_mesh_tasks(&self) -> bool {
        self.0.supports_mesh_tasks()
    }
}
