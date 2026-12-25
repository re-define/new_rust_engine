//! Vendor-agnostic Vulkan 1.3 KHR hardware ray tracing (`VK_KHR_acceleration_structure` +
//! `VK_KHR_ray_query` + `VK_KHR_deferred_host_operations`), decoupled from NV cluster extensions.
//!
//! Works across AMD RDNA2/3/4, Intel Arc, and NVIDIA GPUs. Optional higher-tier capabilities
//! (`VK_KHR_ray_tracing_pipeline`, SER `VK_EXT/NV_ray_tracing_invocation_reorder`, and
//! `VK_EXT_opacity_micromap`) are probed independently without gating standard KHR ray queries.

use crate::convert::vk_buffer;
use crate::device::has_extension;
use crate::mega::AccelerationBuild;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk;
use std::ffi::{CStr, c_void};
use std::sync::Arc;

const EXT_INVOCATION_REORDER_NV: &CStr = c"VK_NV_ray_tracing_invocation_reorder";
const EXT_INVOCATION_REORDER_EXT: &CStr = c"VK_EXT_ray_tracing_invocation_reorder";
const EXT_OPACITY_MICROMAP: &CStr = c"VK_EXT_opacity_micromap";
const STYPE_INVOCATION_REORDER_FEATURES_NV: i32 = 1_000_490_000;
const STYPE_INVOCATION_REORDER_FEATURES_EXT: i32 = 1_000_581_000;

#[repr(C)]
struct InvocationReorderFeaturesProbe {
    s_type: i32,
    p_next: *mut c_void,
    ray_tracing_invocation_reorder: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceFeatures2 for InvocationReorderFeaturesProbe {}

fn query_invocation_reorder(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    s_type: i32,
) -> bool {
    let mut ser_probe = InvocationReorderFeaturesProbe {
        s_type,
        p_next: std::ptr::null_mut(),
        ray_tracing_invocation_reorder: 0,
    };
    let mut ser_f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut ser_probe);
    unsafe { instance.get_physical_device_features2(physical, &mut ser_f2) };
    ser_probe.ray_tracing_invocation_reorder != 0
}

/// Feature probe for standard KHR ray tracing plus optional SER / RT pipeline / OMM queries.
#[derive(Default)]
pub(crate) struct KhrRayTracingProbe {
    pub khr_rt_enabled: bool,
    pub ray_tracing_pipeline: bool,
    pub invocation_reorder: bool,
    pub opacity_micromap: bool,
    pub max_ray_recursion_depth: u32,
}

impl KhrRayTracingProbe {
    pub(crate) fn probe(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        available: &[vk::ExtensionProperties],
        device_exts: &mut Vec<*const i8>,
    ) -> Self {
        let required = [
            ash::khr::acceleration_structure::NAME,
            ash::khr::deferred_host_operations::NAME,
            ash::khr::ray_query::NAME,
        ];
        if !required.iter().all(|&name| has_extension(available, name)) {
            return Self::default();
        }
        let mut accel = vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default();
        let mut query = vk::PhysicalDeviceRayQueryFeaturesKHR::default();
        let mut rt_pipe = vk::PhysicalDeviceRayTracingPipelineFeaturesKHR::default();
        let has_rt_pipe_ext = has_extension(available, ash::khr::ray_tracing_pipeline::NAME);
        let has_ser_ext = has_extension(available, EXT_INVOCATION_REORDER_EXT);
        let has_ser_nv = has_extension(available, EXT_INVOCATION_REORDER_NV);
        let has_omm_ext = has_extension(available, EXT_OPACITY_MICROMAP);

        let mut f = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut accel)
            .push_next(&mut query);
        if has_rt_pipe_ext {
            f = f.push_next(&mut rt_pipe);
        }
        unsafe { instance.get_physical_device_features2(physical, &mut f) };
        if accel.acceleration_structure == 0 || query.ray_query == 0 {
            return Self::default();
        }

        // Standard KHR RT is supported — push only the 3 zero-extra-dependency KHR extensions.
        for name in required {
            device_exts.push(name.as_ptr());
        }

        let ray_tracing_pipeline = has_rt_pipe_ext && rt_pipe.ray_tracing_pipeline != 0;
        let mut max_ray_recursion_depth = 0;
        if ray_tracing_pipeline {
            let mut pipe_props = vk::PhysicalDeviceRayTracingPipelinePropertiesKHR::default();
            let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut pipe_props);
            unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
            max_ray_recursion_depth = pipe_props.max_ray_recursion_depth;
        }

        // Query SER feature flag accurately using the matching EXT/NV structure type.
        let invocation_reorder = (has_ser_ext
            && query_invocation_reorder(instance, physical, STYPE_INVOCATION_REORDER_FEATURES_EXT))
            || (has_ser_nv
                && query_invocation_reorder(
                    instance,
                    physical,
                    STYPE_INVOCATION_REORDER_FEATURES_NV,
                ));

        Self {
            khr_rt_enabled: true,
            ray_tracing_pipeline,
            invocation_reorder,
            opacity_micromap: has_omm_ext,
            max_ray_recursion_depth,
        }
    }
}

/// Device-level standard KHR acceleration structure loader and queried capabilities.
pub struct KhrRayTracingDevice {
    pub(crate) accel: ash::khr::acceleration_structure::Device,
    pub(crate) scratch_alignment: u64,
    pub ray_tracing_pipeline: bool,
    pub invocation_reorder: bool,
    pub opacity_micromap: bool,
    pub max_ray_recursion_depth: u32,
}

impl KhrRayTracingDevice {
    pub(crate) fn load(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
        probe: &KhrRayTracingProbe,
    ) -> Self {
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        Self {
            accel: ash::khr::acceleration_structure::Device::new(instance, device),
            scratch_alignment: u64::from(
                khr.min_acceleration_structure_scratch_offset_alignment
                    .max(1),
            ),
            ray_tracing_pipeline: probe.ray_tracing_pipeline,
            invocation_reorder: probe.invocation_reorder,
            opacity_micromap: probe.opacity_micromap,
            max_ray_recursion_depth: probe.max_ray_recursion_depth,
        }
    }
}

/// Standard triangle mesh input for building a vendor-agnostic `KhrBlas`.
#[derive(Clone, Copy, Debug)]
pub struct KhrBlasInput<'a> {
    pub positions: &'a [[f32; 3]],
    pub indices: &'a [u32],
    pub opaque: bool,
    pub allow_update: bool,
}

#[derive(Clone)]
pub(crate) struct KhrBlasBuild {
    pub(crate) src: vk::AccelerationStructureKHR,
    pub(crate) dst: vk::AccelerationStructureKHR,
    pub(crate) vertices: u64,
    pub(crate) indices: u64,
    pub(crate) vertex_count: u32,
    pub(crate) triangle_count: u32,
    pub(crate) opaque: bool,
    pub(crate) allow_update: bool,
    pub(crate) update: bool,
    pub(crate) scratch: u64,
}

impl KhrBlasBuild {
    pub(crate) fn validate(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        frame.device_address(
            self.vertices,
            u64::from(self.vertex_count) * 12,
            site,
            false,
        )?;
        frame.device_address(
            self.indices,
            u64::from(self.triangle_count) * 12,
            site,
            false,
        )?;
        frame.acceleration(self.dst, site)?;
        frame.device_address(self.scratch, 1, site, true)
    }

    pub(crate) fn record(&self, d: &VulkanDevice, cmd: vk::CommandBuffer) {
        let khr = d.rt_khr.as_ref().expect("enabled KHR ray tracing");
        let geom = [triangle_geometry(
            self.vertices,
            self.indices,
            self.vertex_count,
            self.opaque,
        )];
        let flags = blas_flags(self.allow_update);
        let mut info = vk::AccelerationStructureBuildGeometryInfoKHR::default()
            .ty(vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL)
            .flags(flags)
            .mode(if self.update {
                vk::BuildAccelerationStructureModeKHR::UPDATE
            } else {
                vk::BuildAccelerationStructureModeKHR::BUILD
            })
            .dst_acceleration_structure(self.dst)
            .geometries(&geom)
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: self.scratch,
            });
        if self.update {
            info = info.src_acceleration_structure(self.src);
        }
        let range = vk::AccelerationStructureBuildRangeInfoKHR::default()
            .primitive_count(self.triangle_count);
        unsafe {
            khr.accel
                .cmd_build_acceleration_structures(cmd, &[info], &[&[range]]);
        }
    }
}

fn triangle_geometry(
    vertex_addr: u64,
    index_addr: u64,
    vertex_count: u32,
    opaque: bool,
) -> vk::AccelerationStructureGeometryKHR<'static> {
    let tris = vk::AccelerationStructureGeometryTrianglesDataKHR::default()
        .vertex_format(vk::Format::R32G32B32_SFLOAT)
        .vertex_data(vk::DeviceOrHostAddressConstKHR {
            device_address: vertex_addr,
        })
        .vertex_stride(12)
        .max_vertex(vertex_count.saturating_sub(1))
        .index_type(vk::IndexType::UINT32)
        .index_data(vk::DeviceOrHostAddressConstKHR {
            device_address: index_addr,
        });
    vk::AccelerationStructureGeometryKHR::default()
        .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
        .flags(if opaque {
            vk::GeometryFlagsKHR::OPAQUE
        } else {
            vk::GeometryFlagsKHR::empty()
        })
        .geometry(vk::AccelerationStructureGeometryDataKHR { triangles: tris })
}

fn blas_flags(allow_update: bool) -> vk::BuildAccelerationStructureFlagsKHR {
    if allow_update {
        vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
            | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE
    } else {
        vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
    }
}

/// Vendor-agnostic Vulkan 1.3 `VK_KHR_acceleration_structure` triangle BLAS supporting
/// static `PREFER_FAST_TRACE` builds and dynamic `ALLOW_UPDATE` refits on any HWRT GPU.
pub struct KhrBlas {
    storage: GpuBuffer,
    scratch: GpuBuffer,
    vertices: GpuBuffer,
    indices: GpuBuffer,
    handle: vk::AccelerationStructureKHR,
    pub address: u64,
    pub vertex_count: u32,
    pub triangle_count: u32,
    pub opaque: bool,
    pub allow_update: bool,
}

impl KhrBlas {
    /// Allocate and prepare a standard KHR triangle BLAS build command.
    pub fn build(
        d: &Arc<VulkanDevice>,
        input: &KhrBlasInput<'_>,
    ) -> Result<(Self, AccelerationBuild)> {
        let khr = d
            .rt_khr
            .as_ref()
            .context("standard KHR ray tracing unavailable on this device")?;
        ensure!(!input.positions.is_empty(), "KhrBlas requires vertices");
        ensure!(
            !input.indices.is_empty() && input.indices.len().is_multiple_of(3),
            "KhrBlas requires non-empty triangle index triples"
        );
        let vertex_count = u32::try_from(input.positions.len())?;
        let triangle_count = u32::try_from(input.indices.len() / 3)?;

        let mut vertices = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasVertices",
            std::mem::size_of_val(input.positions) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::CpuToGpu,
        )?;
        vertices.write_mapped(0, bytemuck::cast_slice(input.positions))?;

        let mut indices = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasIndices",
            std::mem::size_of_val(input.indices) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::CpuToGpu,
        )?;
        indices.write_mapped(0, bytemuck::cast_slice(input.indices))?;

        let geom = [triangle_geometry(
            vertices.device_address,
            indices.device_address,
            vertex_count,
            input.opaque,
        )];
        let build_info = vk::AccelerationStructureBuildGeometryInfoKHR::default()
            .ty(vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL)
            .flags(blas_flags(input.allow_update))
            .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
            .geometries(&geom);
        let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
        unsafe {
            khr.accel.get_acceleration_structure_build_sizes(
                vk::AccelerationStructureBuildTypeKHR::DEVICE,
                &build_info,
                &[triangle_count],
                &mut sizes,
            );
        }
        ensure!(
            sizes.acceleration_structure_size > 0,
            "driver returned empty KHR BLAS size"
        );

        let scratch_bytes = sizes
            .build_scratch_size
            .max(sizes.update_scratch_size)
            .max(256);
        let scratch = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasScratch",
            scratch_bytes + khr.scratch_alignment,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasStorage",
            sizes.acceleration_structure_size,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let create = vk::AccelerationStructureCreateInfoKHR::default()
            .buffer(vk_buffer(storage.handle))
            .size(sizes.acceleration_structure_size)
            .ty(vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL);
        let handle = unsafe { khr.accel.create_acceleration_structure(&create, None) }?;
        let address = unsafe {
            khr.accel.get_acceleration_structure_device_address(
                &vk::AccelerationStructureDeviceAddressInfoKHR::default()
                    .acceleration_structure(handle),
            )
        };
        d.validation.acceleration(handle, storage.handle);

        let cmd = AccelerationBuild::khr_blas(KhrBlasBuild {
            src: vk::AccelerationStructureKHR::null(),
            dst: handle,
            vertices: vertices.device_address,
            indices: indices.device_address,
            vertex_count,
            triangle_count,
            opaque: input.opaque,
            allow_update: input.allow_update,
            update: false,
            scratch: scratch
                .device_address
                .next_multiple_of(khr.scratch_alignment),
        });

        Ok((
            Self {
                storage,
                scratch,
                vertices,
                indices,
                handle,
                address,
                vertex_count,
                triangle_count,
                opaque: input.opaque,
                allow_update: input.allow_update,
            },
            cmd,
        ))
    }

    /// Update vertex positions in-place and emit an `UPDATE` refit command for dynamic geometry.
    pub fn refit(
        &mut self,
        d: &Arc<VulkanDevice>,
        positions: &[[f32; 3]],
    ) -> Result<AccelerationBuild> {
        ensure!(
            self.allow_update,
            "cannot refit static KhrBlas built without allow_update"
        );
        ensure!(
            positions.len() == self.vertex_count as usize,
            "refit vertex count {} != BLAS vertex count {}",
            positions.len(),
            self.vertex_count
        );
        let khr = d
            .rt_khr
            .as_ref()
            .context("standard KHR ray tracing unavailable on this device")?;
        self.vertices
            .write_mapped(0, bytemuck::cast_slice(positions))?;
        Ok(AccelerationBuild::khr_blas(KhrBlasBuild {
            src: self.handle,
            dst: self.handle,
            vertices: self.vertices.device_address,
            indices: self.indices.device_address,
            vertex_count: self.vertex_count,
            triangle_count: self.triangle_count,
            opaque: self.opaque,
            allow_update: true,
            update: true,
            scratch: self
                .scratch
                .device_address
                .next_multiple_of(khr.scratch_alignment),
        }))
    }

    pub fn vertex_buffer_handle(&self) -> engine_rhi::BufferHandle {
        self.vertices.handle
    }

    pub fn index_buffer_handle(&self) -> engine_rhi::BufferHandle {
        self.indices.handle
    }

    pub fn vertex_address(&self) -> u64 {
        self.vertices.device_address
    }

    pub fn index_address(&self) -> u64 {
        self.indices.device_address
    }

    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.vertices.handle, site, false)?;
        frame.audit_buffer(self.indices.handle, site, false)?;
        frame.audit_buffer(self.scratch.handle, site, true)?;
        frame.audit_buffer(self.storage.handle, site, true)
    }
}

impl Drop for KhrBlas {
    fn drop(&mut self) {
        self.storage.device.release_acceleration(self.handle);
        if let Some(khr) = self.storage.device.rt_khr.as_ref() {
            unsafe { khr.accel.destroy_acceleration_structure(self.handle, None) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mega::{RayInstance, RayTopLevel};
    use engine_rhi::{RayTracingBackend, RayTracingTier};

    #[test]
    fn standard_khr_blas_build_refit_and_tlas_on_gpu() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        let caps = device.ray_tracing_capabilities();
        if !caps.supports_standard_khr() {
            return Ok(());
        }
        assert!(caps.tier() >= RayTracingTier::StandardKhr);

        let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let indices = [0u32, 1, 2];
        let (mut blas, build_cmd) = KhrBlas::build(
            &device,
            &KhrBlasInput {
                positions: &positions,
                indices: &indices,
                opaque: true,
                allow_update: true,
            },
        )?;
        assert_ne!(blas.address, 0);

        let mut tlas = None;
        let top_cmd = RayTopLevel::prepare(
            &device,
            &mut tlas,
            &[RayInstance {
                transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0xFF00_0001,
                flags: 0,
                blas: blas.address,
            }],
        )?;
        device.immediate_submit_raw(|cmd| {
            build_cmd.record(&device, cmd);
            top_cmd.record(&device, cmd);
        })?;
        assert_ne!(tlas.as_ref().unwrap().address, 0);

        // Exercise in-place dynamic BLAS refit on GPU.
        let deformed = [[0.0, 0.25, 0.0], [1.0, 0.25, 0.0], [0.0, 1.25, 0.0]];
        let refit_cmd = blas.refit(&device, &deformed)?;
        device.immediate_submit_raw(|cmd| {
            refit_cmd.record(&device, cmd);
        })?;
        Ok(())
    }
}
