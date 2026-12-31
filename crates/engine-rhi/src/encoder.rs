//! Backend-agnostic command encoder traits, capability structs, and device extension hooks.

use crate::commands::BarrierPlan;
use crate::handles::{BufferHandle, DeviceSize, ImageHandle, PipelineHandle, PipelineLayoutHandle};
use crate::types::{BufferCopy, BufferImageCopy, ImageLayout, IndexType, Rect2D, ShaderStage};
use anyhow::Result;
use std::any::Any;
use std::ffi::CString;
use std::sync::Arc;

/// Backend-agnostic graphics command encoder implemented by secondary/primary render recorders.
pub trait RenderEncoder {
    fn set_viewport_scissor(&self, rect: Rect2D);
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
}

impl RayTracingCapabilities {
    /// Classify the highest supported hardware ray-tracing tier.
    #[inline]
    pub const fn tier(self) -> RayTracingTier {
        if !self.supports_standard_khr() {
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
    pub r11g11b10_storage: bool,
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
pub struct NativeDeviceHandle(Arc<dyn Any + Send + Sync>);

impl NativeDeviceHandle {
    #[inline]
    pub fn new<T: Send + Sync + 'static>(device: Arc<T>) -> Self {
        Self(device)
    }

    #[inline]
    pub fn downcast_arc<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.0).downcast::<T>().ok()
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

#[cfg(test)]
mod tests {
    use super::{RayTracingCapabilities, RayTracingTier};

    #[test]
    fn ray_tracing_tiers_classify_all_vendor_profiles() {
        let none = RayTracingCapabilities::default();
        assert_eq!(none.tier(), RayTracingTier::None);
        assert!(!none.supports_standard_khr());

        let amd_rdna = RayTracingCapabilities {
            ray_query: true,
            acceleration_structure: true,
            ..Default::default()
        };
        assert_eq!(amd_rdna.tier(), RayTracingTier::StandardKhr);
        assert!(amd_rdna.supports_standard_khr());

        let nv_clas = RayTracingCapabilities {
            cluster_acceleration: true,
            ..amd_rdna
        };
        assert_eq!(nv_clas.tier(), RayTracingTier::ClusterAccelerated);

        let ser = RayTracingCapabilities {
            ray_tracing_pipeline: true,
            invocation_reorder: true,
            ..nv_clas
        };
        assert_eq!(ser.tier(), RayTracingTier::PathTracingSer);

        for partial in [
            RayTracingCapabilities {
                ray_query: false,
                ..ser
            },
            RayTracingCapabilities {
                acceleration_structure: false,
                ..ser
            },
        ] {
            assert_eq!(partial.tier(), RayTracingTier::None, "{partial:?}");
            assert!(!partial.supports_standard_khr());
        }
    }
}
