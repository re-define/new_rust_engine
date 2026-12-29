//! Headless backend-agnostic Mock RHI implementation for unit testing RDG compilers,
//! render feature encoders, and resource-lifetime auditors without a Vulkan driver or GPU.

use crate::commands::{BarrierPlan, ResourceAuditFrame, ResourceSiteDesc};
use crate::encoder::{ImmediateEncoder, RayTracingBackend, RayTracingCapabilities, RenderEncoder};
use crate::handles::{
    BufferHandle, DeviceSize, ImageHandle, ImageViewHandle, PipelineHandle, PipelineLayoutHandle,
};
use crate::types::{BufferCopy, BufferImageCopy, ImageLayout, IndexType, ShaderStage};
use anyhow::{Result, ensure};
use std::any::Any;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

/// Recorded command emitted against [`MockRenderEncoder`] or [`MockImmediateEncoder`].
#[derive(Clone, Debug)]
pub enum MockCmd {
    BindGraphicsPipeline(PipelineHandle),
    PushConstants(Vec<u8>),
    BindIndexBuffer {
        buffer: BufferHandle,
        offset: u64,
        index_type: IndexType,
    },
    Draw {
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndirect {
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    },
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    },
    DrawIndexedIndirect {
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    },
    DrawMeshTasksIndirect {
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    },
    PipelineBarrier(BarrierPlan),
    CopyBuffer {
        src: BufferHandle,
        dst: BufferHandle,
        regions: Vec<BufferCopy>,
    },
    FillBuffer {
        buffer: BufferHandle,
        offset: u64,
        size: u64,
        value: u32,
    },
    CopyBufferToImage {
        src_buffer: BufferHandle,
        dst_image: ImageHandle,
        dst_layout: ImageLayout,
        regions: Vec<BufferImageCopy>,
    },
    BindComputePipeline(PipelineHandle),
    ComputePushConstants {
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: Vec<u8>,
    },
    Dispatch([u32; 3]),
}

#[derive(Debug, Default)]
struct CommandLog(Mutex<Vec<MockCmd>>);

impl CommandLog {
    fn push(&self, cmd: MockCmd) {
        self.0.lock().unwrap().push(cmd);
    }

    fn snapshot(&self) -> Vec<MockCmd> {
        self.0.lock().unwrap().clone()
    }

    fn take(&self) -> Vec<MockCmd> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    fn count(&self, predicate: impl Fn(&MockCmd) -> bool) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|&cmd| predicate(cmd))
            .count()
    }
}

/// Recording mock for [`RenderEncoder`] usable in pure-CPU tests.
#[derive(Debug, Default)]
pub struct MockRenderEncoder {
    commands: CommandLog,
    mesh_tasks: bool,
}

impl MockRenderEncoder {
    pub fn new(mesh_tasks: bool) -> Self {
        Self {
            commands: CommandLog::default(),
            mesh_tasks,
        }
    }

    pub fn commands(&self) -> Vec<MockCmd> {
        self.commands.snapshot()
    }

    pub fn take_commands(&self) -> Vec<MockCmd> {
        self.commands.take()
    }

    pub fn draw_count(&self) -> usize {
        self.commands.count(|c| {
            matches!(
                c,
                MockCmd::Draw { .. }
                    | MockCmd::DrawIndirect { .. }
                    | MockCmd::DrawIndexed { .. }
                    | MockCmd::DrawIndexedIndirect { .. }
                    | MockCmd::DrawMeshTasksIndirect { .. }
            )
        })
    }
}

impl RenderEncoder for MockRenderEncoder {
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        self.commands.push(MockCmd::BindGraphicsPipeline(pipeline));
    }

    fn push_constants_bytes(&self, bytes: &[u8]) {
        self.commands.push(MockCmd::PushConstants(bytes.to_vec()));
    }

    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType) {
        self.commands.push(MockCmd::BindIndexBuffer {
            buffer,
            offset,
            index_type,
        });
    }

    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
        self.commands.push(MockCmd::Draw {
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        });
    }

    fn draw_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.commands.push(MockCmd::DrawIndirect {
            buffer,
            offset,
            draw_count,
            stride,
        });
    }

    fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    ) {
        self.commands.push(MockCmd::DrawIndexed {
            index_count,
            instance_count,
            first_index,
            vertex_offset,
            first_instance,
        });
    }

    fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.commands.push(MockCmd::DrawIndexedIndirect {
            buffer,
            offset,
            draw_count,
            stride,
        });
    }

    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.commands.push(MockCmd::DrawMeshTasksIndirect {
            buffer,
            offset,
            draw_count,
            stride,
        });
    }

    fn supports_mesh_tasks(&self) -> bool {
        self.mesh_tasks
    }
}

/// Recording mock for [`ImmediateEncoder`] usable in pure-CPU upload/compute tests.
#[derive(Debug, Default)]
pub struct MockImmediateEncoder {
    commands: CommandLog,
}

impl MockImmediateEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commands(&self) -> Vec<MockCmd> {
        self.commands.snapshot()
    }

    pub fn take_commands(&self) -> Vec<MockCmd> {
        self.commands.take()
    }

    pub fn dispatch_count(&self) -> usize {
        self.commands.count(|c| matches!(c, MockCmd::Dispatch(_)))
    }

    pub fn barrier_count(&self) -> usize {
        self.commands
            .count(|c| matches!(c, MockCmd::PipelineBarrier(_)))
    }
}

impl ImmediateEncoder for MockImmediateEncoder {
    fn pipeline_barrier(&self, plan: &BarrierPlan) {
        self.commands.push(MockCmd::PipelineBarrier(plan.clone()));
    }

    fn copy_buffer(&self, src: BufferHandle, dst: BufferHandle, regions: &[BufferCopy]) {
        self.commands.push(MockCmd::CopyBuffer {
            src,
            dst,
            regions: regions.to_vec(),
        });
    }

    fn fill_buffer(&self, buffer: BufferHandle, offset: u64, size: u64, value: u32) {
        self.commands.push(MockCmd::FillBuffer {
            buffer,
            offset,
            size,
            value,
        });
    }

    fn copy_buffer_to_image(
        &self,
        src_buffer: BufferHandle,
        dst_image: ImageHandle,
        dst_layout: ImageLayout,
        regions: &[BufferImageCopy],
    ) {
        self.commands.push(MockCmd::CopyBufferToImage {
            src_buffer,
            dst_image,
            dst_layout,
            regions: regions.to_vec(),
        });
    }

    fn bind_compute_pipeline(&self, pipeline: PipelineHandle) {
        self.commands.push(MockCmd::BindComputePipeline(pipeline));
    }

    fn push_constants_bytes(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: &[u8],
    ) {
        self.commands.push(MockCmd::ComputePushConstants {
            layout,
            stages,
            offset,
            bytes: bytes.to_vec(),
        });
    }

    fn dispatch(&self, x: u32, y: u32, z: u32) {
        self.commands.push(MockCmd::Dispatch([x, y, z]));
    }
}

/// Configurable mock [`RayTracingBackend`] for capability-tier unit tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct MockRayTracingBackend {
    pub capabilities: RayTracingCapabilities,
}

impl MockRayTracingBackend {
    pub const fn none() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_query: false,
                acceleration_structure: false,
                cluster_acceleration: false,
                partitioned_acceleration: false,
                ray_tracing_pipeline: false,
                invocation_reorder: false,
            },
        }
    }

    pub const fn standard_khr() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_query: true,
                acceleration_structure: true,
                ..Self::none().capabilities
            },
        }
    }

    pub const fn cluster_accelerated() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                cluster_acceleration: true,
                partitioned_acceleration: true,
                ..Self::standard_khr().capabilities
            },
        }
    }

    pub const fn path_tracing_ser() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_tracing_pipeline: true,
                invocation_reorder: true,
                ..Self::cluster_accelerated().capabilities
            },
        }
    }
}

impl RayTracingBackend for MockRayTracingBackend {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities {
        self.capabilities
    }
}

/// Recorded image/buffer audit event observed by [`MockResourceAudit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MockAuditAccess {
    pub site: ResourceSiteDesc,
    pub write: bool,
}

/// Physical transient alias span `(heap_id, byte_range)` recorded by [`MockResourceAudit`].
pub type AliasSpan = (u32, Range<u64>);

/// Headless [`ResourceAuditFrame`] double for validating RDG manifests without Vulkan.
#[derive(Debug, Default)]
pub struct MockResourceAudit {
    pub strict_imports: bool,
    pub imported_images: HashMap<ImageHandle, (ImageViewHandle, Option<AliasSpan>)>,
    pub imported_buffers: HashMap<BufferHandle, Option<AliasSpan>>,
    pub image_slots: Vec<(ImageHandle, u32, u32)>,
    pub image_audits: Vec<(ImageHandle, MockAuditAccess)>,
    pub buffer_audits: Vec<(BufferHandle, MockAuditAccess)>,
    pub rejections: Mutex<Vec<String>>,
    pub executed_signals: Mutex<Vec<u64>>,
}

impl MockResourceAudit {
    pub fn strict() -> Self {
        Self {
            strict_imports: true,
            ..Self::default()
        }
    }
}

impl ResourceAuditFrame for MockResourceAudit {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn import_image(
        &mut self,
        image: ImageHandle,
        view: ImageViewHandle,
        alias: Option<(u32, Range<u64>)>,
    ) {
        self.imported_images.insert(image, (view, alias));
    }

    fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32) {
        self.image_slots.push((image, binding, slot));
    }

    fn import_buffer(&mut self, buffer: BufferHandle, alias: Option<(u32, Range<u64>)>) {
        self.imported_buffers.insert(buffer, alias);
    }

    fn record_rejection(&self, error: &anyhow::Error) {
        self.rejections.lock().unwrap().push(error.to_string());
    }

    fn audit_image(
        &mut self,
        image: ImageHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        if self.strict_imports {
            ensure!(
                self.imported_images.contains_key(&image),
                "MockResourceAudit: image {image:?} used at {site:?} was never imported"
            );
        }
        self.image_audits
            .push((image, MockAuditAccess { site, write }));
        Ok(())
    }

    fn audit_buffer(
        &mut self,
        buffer: BufferHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        if self.strict_imports {
            ensure!(
                self.imported_buffers.contains_key(&buffer),
                "MockResourceAudit: buffer {buffer:?} used at {site:?} was never imported"
            );
        }
        self.buffer_audits
            .push((buffer, MockAuditAccess { site, write }));
        Ok(())
    }

    fn audit_sampled_slot(&mut self, _slot: u32, _site: ResourceSiteDesc) -> Result<()> {
        Ok(())
    }

    fn audit_device_address(
        &mut self,
        _address: u64,
        _size: u64,
        _site: ResourceSiteDesc,
        _write: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn before_execute(&self, signal: u64) -> Result<()> {
        self.executed_signals.lock().unwrap().push(signal);
        Ok(())
    }
}

mod device;
pub use device::{MockRhiBuffer, MockRhiDevice, MockRhiImage};

#[cfg(test)]
mod tests;
