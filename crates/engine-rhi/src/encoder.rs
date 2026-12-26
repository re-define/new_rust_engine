//! Backend-agnostic command encoder traits, capability structs, and device extension hooks.

use crate::commands::BarrierPlan;
use crate::handles::{BufferHandle, DeviceSize, ImageHandle, PipelineHandle, PipelineLayoutHandle};
use crate::types::{BufferCopy, BufferImageCopy, ImageLayout, IndexType, ShaderStage};
use anyhow::Result;
use std::ffi::CString;

/// Backend-agnostic graphics command encoder implemented by secondary/primary render recorders.
pub trait RenderEncoder {
    fn bind_graphics_pipeline(&self, pipeline: PipelineHandle);
    fn push_constants_bytes(&self, bytes: &[u8]);
    fn bind_index_buffer(&self, buffer: BufferHandle, offset: u64, index_type: IndexType);
    fn draw(&self, vertex_count: u32, instance_count: u32, first_vertex: u32, first_instance: u32);
    fn draw_indirect(&self, buffer: BufferHandle, offset: DeviceSize, draw_count: u32, stride: u32);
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
    /// Indirect indexed draw whose draw count is read from a GPU buffer (`vkCmdDrawIndexedIndirectCount`).
    fn draw_indexed_indirect_count(
        &self,
        buffer: BufferHandle,
        offset: DeviceSize,
        count_buffer: BufferHandle,
        count_offset: DeviceSize,
        max_draw_count: u32,
        stride: u32,
    ) {
        let _ = (count_buffer, count_offset);
        self.draw_indexed_indirect(buffer, offset, max_draw_count, stride);
    }
    fn supports_draw_indirect_count(&self) -> bool {
        false
    }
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

/// Tiered hardware ray-tracing capability classification across GPU vendors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RayTracingTier {
    /// No hardware ray-tracing support; screen-space/software fallbacks only.
    #[default]
    None = 0,
    /// Standard vendor-agnostic Vulkan KHR ray queries + triangle BLAS/TLAS (AMD RDNA2+, Intel Arc, RTX 20+).
    StandardKhr = 1,
    /// Cluster-accelerated BLAS/CLAS mega-geometry (NVIDIA `VK_NV_cluster_acceleration_structure`).
    ClusterAccelerated = 2,
    /// Full hardware path-tracing tier with Shader Execution Reordering (SER) and RT pipelines.
    PathTracingSer = 3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RayTracingCapabilities {
    pub ray_query: bool,
    pub acceleration_structure: bool,
    pub cluster_acceleration: bool,
    pub partitioned_acceleration: bool,
    pub ray_tracing_pipeline: bool,
    pub invocation_reorder: bool,
    pub opacity_micromap: bool,
    pub max_ray_recursion_depth: u32,
    pub max_cluster_triangles: u32,
    pub max_cluster_vertices: u32,
    pub max_partition_count: u32,
}

impl RayTracingCapabilities {
    /// Classify the highest supported hardware ray-tracing tier.
    #[inline]
    pub const fn tier(self) -> RayTracingTier {
        if !(self.ray_query && self.acceleration_structure) {
            return RayTracingTier::None;
        }
        if self.ray_tracing_pipeline && self.invocation_reorder {
            RayTracingTier::PathTracingSer
        } else if self.cluster_acceleration {
            RayTracingTier::ClusterAccelerated
        } else {
            RayTracingTier::StandardKhr
        }
    }

    #[inline]
    pub const fn supports_standard_khr(self) -> bool {
        self.ray_query && self.acceleration_structure
    }
}

/// Hardware ray-tracing capability abstraction decouples upper renderers from vendor-specific RT backends.
pub trait RayTracingBackend {
    fn ray_tracing_capabilities(&self) -> RayTracingCapabilities;

    #[inline]
    fn ray_tracing_tier(&self) -> RayTracingTier {
        self.ray_tracing_capabilities().tier()
    }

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

    #[inline]
    fn supports_partitioned_acceleration(&self) -> bool {
        self.ray_tracing_capabilities().partitioned_acceleration
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceCapabilities {
    pub mesh_shader: bool,
    pub task_shader: bool,
    pub int64_atomics: bool,
    pub bc_compression: bool,
    pub draw_indirect_count: bool,
    pub descriptor_buffer: bool,
    pub shader_object: bool,
    pub max_push_constants_size: u32,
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

/// Type-erased handle to the underlying native RHI device passed to external SDK
/// bridges (e.g. NVIDIA NGX) without leaking concrete Vulkan types into `engine-render-core`.
#[derive(Clone)]
pub struct NativeDeviceHandle(std::sync::Arc<dyn std::any::Any + Send + Sync>);

impl NativeDeviceHandle {
    #[inline]
    pub fn new<T: Send + Sync + 'static>(device: std::sync::Arc<T>) -> Self {
        Self(device)
    }

    #[inline]
    pub fn downcast_arc<T: Send + Sync + 'static>(&self) -> Option<std::sync::Arc<T>> {
        std::sync::Arc::clone(&self.0).downcast::<T>().ok()
    }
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
