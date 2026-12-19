//! Backend-agnostic command encoder traits, capability structs, and device extension hooks.

use crate::commands::BarrierPlan;
use crate::handles::{
    BufferHandle, DescriptorSetHandle, DeviceSize, ImageHandle, PipelineHandle,
    PipelineLayoutHandle,
};
use crate::types::{BufferCopy, BufferImageCopy, ImageLayout, IndexType, ShaderStage};
use anyhow::Result;
use std::ffi::CString;

/// Backend-agnostic graphics command encoder implemented by secondary/primary render recorders.
pub trait RenderEncoder {
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle);
    fn push_constants_bytes(&self, bytes: &[u8]);
    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType);
    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32);
    fn draw_indexed(
        &self,
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    );
    fn draw_indexed_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    );
    fn draw_mesh_tasks_indirect(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        draw_count: u32,
        stride: u32,
    );
    fn supports_mesh_tasks(&self) -> bool;

    #[inline]
    fn push_constants<T: bytemuck::Pod>(&self, data: &T)
    where
        Self: Sized,
    {
        self.push_constants_bytes(bytemuck::bytes_of(data));
    }
}

/// Backend-agnostic encoder for synchronous initialization / transfer / test submissions.
pub trait ImmediateEncoder {
    fn pipeline_barrier(&self, plan: &BarrierPlan);
    fn copy_buffer(&self, src: BufferHandle, dst: BufferHandle, regions: &[BufferCopy]);
    fn fill_buffer(&self, buffer: BufferHandle, offset: u64, size: u64, value: u32);
    fn copy_buffer_to_image(
        &self,
        src_buffer: BufferHandle,
        dst_image: ImageHandle,
        dst_layout: ImageLayout,
        regions: &[BufferImageCopy],
    );
    fn bind_compute_pipeline(&self, pipeline: PipelineHandle);
    fn bind_compute_descriptors(&self, layout: PipelineLayoutHandle, set: DescriptorSetHandle);
    fn push_constants_bytes(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        bytes: &[u8],
    );
    fn dispatch(&self, x: u32, y: u32, z: u32);

    #[inline]
    fn push_constants<T: bytemuck::Pod>(
        &self,
        layout: PipelineLayoutHandle,
        stages: ShaderStage,
        offset: u32,
        data: &T,
    ) where
        Self: Sized,
    {
        self.push_constants_bytes(layout, stages, offset, bytemuck::bytes_of(data));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RayTracingCapabilities {
    pub ray_query: bool,
    pub acceleration_structure: bool,
    pub cluster_acceleration: bool,
    pub max_cluster_triangles: u32,
    pub max_cluster_vertices: u32,
}

/// Hardware ray-tracing capability abstraction decouples upper renderers from vendor-specific RT backends.
pub trait RayTracingBackend {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities;

    #[inline]
    fn supports_ray_queries(&self) -> bool {
        self.ray_tracing_capabilities().ray_query
    }

    #[inline]
    fn supports_acceleration_structures(&self) -> bool {
        self.ray_tracing_capabilities().acceleration_structure
    }

    #[inline]
    fn supports_cluster_acceleration(&self) -> bool {
        self.ray_tracing_capabilities().cluster_acceleration
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceCapabilities {
    pub mesh_shader: bool,
    pub task_shader: bool,
    pub int64_atomics: bool,
    pub bc_compression: bool,
    pub ray_tracing: RayTracingCapabilities,
}

/// Backend-specific opaque handles passed to `ExtensionRequest::device_extensions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDeviceProbe {
    Vulkan {
        instance_raw: u64,
        physical_device_raw: u64,
    },
}

/// Optional device bootstrap hook for external SDK plugins (e.g. DLSS/NGX, FSR, XeSS).
pub trait ExtensionRequest {
    fn instance_extensions(&mut self) -> Result<Vec<CString>> {
        Ok(Vec::new())
    }

    fn device_extensions(&mut self, _probe: NativeDeviceProbe) -> Result<Vec<CString>> {
        Ok(Vec::new())
    }
}
