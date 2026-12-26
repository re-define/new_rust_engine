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
use std::collections::{HashMap, HashSet};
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
    DrawIndexedIndirectCount {
        buffer: BufferHandle,
        offset: DeviceSize,
        count_buffer: BufferHandle,
        count_offset: DeviceSize,
        max_draw_count: u32,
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

/// Recording mock for [`RenderEncoder`] usable in pure-CPU tests.
#[derive(Debug, Default)]
pub struct MockRenderEncoder {
    commands: Mutex<Vec<MockCmd>>,
    mesh_tasks: bool,
    draw_indirect_count: bool,
}

impl MockRenderEncoder {
    pub fn new(mesh_tasks: bool, draw_indirect_count: bool) -> Self {
        Self {
            commands: Mutex::new(Vec::new()),
            mesh_tasks,
            draw_indirect_count,
        }
    }

    pub fn commands(&self) -> Vec<MockCmd> {
        self.commands.lock().unwrap().clone()
    }

    pub fn take_commands(&self) -> Vec<MockCmd> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }

    pub fn draw_count(&self) -> usize {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    MockCmd::Draw { .. }
                        | MockCmd::DrawIndexed { .. }
                        | MockCmd::DrawIndexedIndirect { .. }
                        | MockCmd::DrawIndexedIndirectCount { .. }
                        | MockCmd::DrawMeshTasksIndirect { .. }
                )
            })
            .count()
    }
}

impl RenderEncoder for MockRenderEncoder {
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::BindGraphicsPipeline(pipeline));
    }

    fn push_constants_bytes(&self, bytes: &[u8]) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::PushConstants(bytes.to_vec()));
    }

    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::BindIndexBuffer {
                buffer,
                offset,
                index_type,
            });
    }

    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32) {
        self.commands.lock().unwrap().push(MockCmd::Draw {
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        });
    }

    fn draw_indirect(&self, buffer: BufferHandle, offset: DeviceSize, draw_count: u32, stride: u32) {
        self.commands.lock().unwrap().push(MockCmd::DrawIndirect {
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
        self.commands.lock().unwrap().push(MockCmd::DrawIndexed {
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
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::DrawIndexedIndirect {
                buffer,
                offset,
                draw_count,
                stride,
            });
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
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::DrawIndexedIndirectCount {
                buffer,
                offset,
                count_buffer,
                count_offset,
                max_draw_count,
                stride,
            });
    }

    fn supports_draw_indirect_count(&self) -> bool {
        self.draw_indirect_count
    }

    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    ) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::DrawMeshTasksIndirect {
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
    commands: Mutex<Vec<MockCmd>>,
}

impl MockImmediateEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn commands(&self) -> Vec<MockCmd> {
        self.commands.lock().unwrap().clone()
    }

    pub fn take_commands(&self) -> Vec<MockCmd> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }

    pub fn dispatch_count(&self) -> usize {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| matches!(c, MockCmd::Dispatch(_)))
            .count()
    }

    pub fn barrier_count(&self) -> usize {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| matches!(c, MockCmd::PipelineBarrier(_)))
            .count()
    }
}

impl ImmediateEncoder for MockImmediateEncoder {
    fn pipeline_barrier(&self, plan: &BarrierPlan) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::PipelineBarrier(plan.clone()));
    }

    fn copy_buffer(&self, src: BufferHandle, dst: BufferHandle, regions: &[BufferCopy]) {
        self.commands.lock().unwrap().push(MockCmd::CopyBuffer {
            src,
            dst,
            regions: regions.to_vec(),
        });
    }

    fn fill_buffer(&self, buffer: BufferHandle, offset: u64, size: u64, value: u32) {
        self.commands.lock().unwrap().push(MockCmd::FillBuffer {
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
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::CopyBufferToImage {
                src_buffer,
                dst_image,
                dst_layout,
                regions: regions.to_vec(),
            });
    }

    fn bind_compute_pipeline(&self, pipeline: PipelineHandle) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::BindComputePipeline(pipeline));
    }

    fn push_constants_bytes(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: &[u8],
    ) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::ComputePushConstants {
                layout,
                stages,
                offset,
                bytes: bytes.to_vec(),
            });
    }

    fn dispatch(&self, x: u32, y: u32, z: u32) {
        self.commands
            .lock()
            .unwrap()
            .push(MockCmd::Dispatch([x, y, z]));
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
                opacity_micromap: false,
                max_ray_recursion_depth: 0,
                max_cluster_triangles: 0,
                max_cluster_vertices: 0,
                max_partition_count: 0,
            },
        }
    }

    pub const fn standard_khr() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_query: true,
                acceleration_structure: true,
                cluster_acceleration: false,
                partitioned_acceleration: false,
                ray_tracing_pipeline: false,
                invocation_reorder: false,
                opacity_micromap: false,
                max_ray_recursion_depth: 1,
                max_cluster_triangles: 0,
                max_cluster_vertices: 0,
                max_partition_count: 0,
            },
        }
    }

    pub const fn cluster_accelerated() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_query: true,
                acceleration_structure: true,
                cluster_acceleration: true,
                partitioned_acceleration: true,
                ray_tracing_pipeline: false,
                invocation_reorder: false,
                opacity_micromap: false,
                max_ray_recursion_depth: 1,
                max_cluster_triangles: 128,
                max_cluster_vertices: 256,
                max_partition_count: 4096,
            },
        }
    }

    pub const fn path_tracing_ser() -> Self {
        Self {
            capabilities: RayTracingCapabilities {
                ray_query: true,
                acceleration_structure: true,
                cluster_acceleration: true,
                partitioned_acceleration: true,
                ray_tracing_pipeline: true,
                invocation_reorder: true,
                opacity_micromap: true,
                max_ray_recursion_depth: 8,
                max_cluster_triangles: 128,
                max_cluster_vertices: 256,
                max_partition_count: 4096,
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
    pub known_images: HashSet<ImageHandle>,
    pub known_buffers: HashSet<BufferHandle>,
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
        self.known_images.insert(image);
        self.imported_images.insert(image, (view, alias));
    }

    fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32) {
        self.image_slots.push((image, binding, slot));
    }

    fn import_buffer(&mut self, buffer: BufferHandle, alias: Option<(u32, Range<u64>)>) {
        self.known_buffers.insert(buffer);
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
                self.known_images.contains(&image),
                "MockResourceAudit: image {:?} used at {:?} was never imported",
                image,
                site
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
                self.known_buffers.contains(&buffer),
                "MockResourceAudit: buffer {:?} used at {:?} was never imported",
                buffer,
                site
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

/// Headless mock buffer implementing [`crate::RhiBuffer`] for zero-GPU unit tests.
pub struct MockRhiBuffer {
    pub name: String,
    pub handle: BufferHandle,
    pub device_address: u64,
    pub bytes: Vec<u8>,
}

impl crate::RhiBuffer for MockRhiBuffer {
    fn handle(&self) -> BufferHandle {
        self.handle
    }
    fn device_address(&self) -> u64 {
        self.device_address
    }
    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        ensure!(
            offset.saturating_add(data.len()) <= self.bytes.len(),
            "MockRhiBuffer '{}' write out of bounds: {offset}..{} > {}",
            self.name,
            offset + data.len(),
            self.bytes.len()
        );
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }
}

/// Headless mock 2D image implementing [`crate::RhiImage`] for zero-GPU unit tests.
pub struct MockRhiImage {
    pub name: String,
    pub handle: ImageHandle,
    pub view: ImageViewHandle,
    pub extent: crate::Extent3D,
    pub format: crate::Format,
    pub aspect: crate::ImageAspect,
    pub mip_levels: u32,
}

impl crate::RhiImage for MockRhiImage {
    fn handle(&self) -> ImageHandle {
        self.handle
    }
    fn view(&self) -> ImageViewHandle {
        self.view
    }
    fn extent(&self) -> crate::Extent3D {
        self.extent
    }
    fn format(&self) -> crate::Format {
        self.format
    }
    fn aspect(&self) -> crate::ImageAspect {
        self.aspect
    }
    fn mip_levels(&self) -> u32 {
        self.mip_levels
    }
}

/// Headless mock [`crate::RhiDevice`] assigning deterministic handles, BDAs, and bindless slots.
pub struct MockRhiDevice {
    capabilities: crate::DeviceCapabilities,
    next_id: std::sync::atomic::AtomicU64,
    next_sampled: std::sync::atomic::AtomicU32,
    next_storage: std::sync::atomic::AtomicU32,
    pub immediate_cmds: Mutex<Vec<MockCmd>>,
}

impl Default for MockRhiDevice {
    fn default() -> Self {
        Self::new(crate::DeviceCapabilities::default())
    }
}

impl MockRhiDevice {
    pub fn new(capabilities: crate::DeviceCapabilities) -> Self {
        Self {
            capabilities,
            next_id: std::sync::atomic::AtomicU64::new(1),
            next_sampled: std::sync::atomic::AtomicU32::new(0),
            next_storage: std::sync::atomic::AtomicU32::new(0),
            immediate_cmds: Mutex::new(Vec::new()),
        }
    }
}

impl crate::RhiDevice for MockRhiDevice {
    fn capabilities(&self) -> crate::DeviceCapabilities {
        self.capabilities
    }

    fn create_buffer(&self, desc: crate::RhiBufferDesc<'_>) -> Result<Box<dyn crate::RhiBuffer>> {
        let id = self
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let size = desc.size.max(16) as usize;
        Ok(Box::new(MockRhiBuffer {
            name: desc.name.to_owned(),
            handle: BufferHandle::from_raw(id),
            device_address: 0x1000_0000 + id * 0x1000,
            bytes: vec![0u8; size],
        }))
    }

    fn create_image_2d(&self, desc: crate::RhiImageDesc<'_>) -> Result<Box<dyn crate::RhiImage>> {
        let id = self
            .next_id
            .fetch_add(2, std::sync::atomic::Ordering::Relaxed);
        Ok(Box::new(MockRhiImage {
            name: desc.name.to_owned(),
            handle: ImageHandle::from_raw(id),
            view: ImageViewHandle::from_raw(id + 1),
            extent: crate::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: 1,
            },
            format: desc.format,
            aspect: desc.aspect,
            mip_levels: desc.mip_levels,
        }))
    }

    fn register_sampled_image(&self, _view: ImageViewHandle, _layout: ImageLayout) -> u32 {
        self.next_sampled
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn register_storage_image(&self, _view: ImageViewHandle) -> u32 {
        self.next_storage
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn immediate_submit(&self, record: &mut dyn FnMut(&dyn ImmediateEncoder)) -> Result<()> {
        let enc = MockImmediateEncoder::new();
        record(&enc);
        self.immediate_cmds
            .lock()
            .unwrap()
            .extend(enc.take_commands());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::RayTracingTier;

    #[test]
    fn mock_rhi_device_allocates_resources_and_records_immediate_submits() -> Result<()> {
        use crate::{
            BufferUsage, Format, ImageAspect, ImageUsage, MemoryLocation, RhiBufferDesc, RhiDevice,
            RhiImageDesc,
        };
        let dev = MockRhiDevice::default();
        let mut buf = dev.create_buffer(RhiBufferDesc {
            name: "test_buf",
            size: 64,
            usage: BufferUsage::STORAGE_BUFFER,
            location: MemoryLocation::CpuToGpu,
            memory_class: 0,
        })?;
        buf.write_mapped(0, &[1, 2, 3, 4])?;
        assert_eq!(buf.size(), 64);
        assert_ne!(buf.device_address(), 0);

        let img = dev.create_image_2d(RhiImageDesc {
            name: "test_img",
            width: 32,
            height: 16,
            format: Format::R16G16B16A16Sfloat,
            usage: ImageUsage::SAMPLED | ImageUsage::STORAGE,
            aspect: ImageAspect::COLOR,
            mip_levels: 1,
            memory_class: 0,
        })?;
        let s = dev.register_sampled_image(img.view(), ImageLayout::ShaderReadOnlyOptimal);
        let u = dev.register_storage_image(img.view());
        assert_eq!((s, u), (0, 0));

        let handle = buf.handle();
        dev.immediate_submit(&mut |enc| {
            enc.fill_buffer(handle, 0, 64, 0);
        })?;
        assert_eq!(dev.immediate_cmds.lock().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn mock_encoders_record_graphics_and_compute_commands() {
        let gfx = MockRenderEncoder::new(true, true);
        assert!(gfx.supports_mesh_tasks());
        assert!(gfx.supports_draw_indirect_count());
        gfx.bind_graphics_pipeline(PipelineHandle::from_raw(7));
        gfx.push_constants(&[1u32, 2u32]);
        gfx.draw(3, 1, 0, 0);
        gfx.draw_mesh_tasks_indirect(BufferHandle::from_raw(9), 0, 4, 16);
        assert_eq!(gfx.draw_count(), 2);
        assert_eq!(gfx.take_commands().len(), 4);
        assert!(gfx.commands().is_empty());

        let imm = MockImmediateEncoder::new();
        imm.bind_compute_pipeline(PipelineHandle::from_raw(11));
        imm.pipeline_barrier(&BarrierPlan::default());
        imm.dispatch(8, 8, 1);
        assert_eq!(imm.dispatch_count(), 1);
        assert_eq!(imm.barrier_count(), 1);
    }

    #[test]
    fn mock_rt_backend_classifies_all_tiers() {
        assert_eq!(
            MockRayTracingBackend::none().ray_tracing_tier(),
            RayTracingTier::None
        );
        assert_eq!(
            MockRayTracingBackend::standard_khr().ray_tracing_tier(),
            RayTracingTier::StandardKhr
        );
        assert_eq!(
            MockRayTracingBackend::cluster_accelerated().ray_tracing_tier(),
            RayTracingTier::ClusterAccelerated
        );
        assert_eq!(
            MockRayTracingBackend::path_tracing_ser().ray_tracing_tier(),
            RayTracingTier::PathTracingSer
        );
    }

    #[test]
    fn mock_resource_audit_enforces_strict_imports() -> Result<()> {
        let mut audit = MockResourceAudit::strict();
        let img = ImageHandle::from_raw(1);
        let site = ResourceSiteDesc::new("Lighting", "ShadowPass", "Graphics");
        assert!(audit.audit_image(img, site, true).is_err());

        audit.import_image(img, ImageViewHandle::from_raw(2), None);
        audit.audit_image(img, site, true)?;
        audit.before_execute(42)?;
        assert_eq!(audit.image_audits.len(), 1);
        assert_eq!(*audit.executed_signals.lock().unwrap(), vec![42]);
        Ok(())
    }
}
