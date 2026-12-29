//! Vendor-agnostic Vulkan 1.3 KHR hardware ray tracing (`VK_KHR_acceleration_structure` +
//! `VK_KHR_ray_query` + `VK_KHR_deferred_host_operations`), decoupled from NV cluster extensions.
//!
//! Works across AMD RDNA2/3/4, Intel Arc, and NVIDIA GPUs.

use crate::convert::vk_buffer;
use crate::device::has_extension;
use crate::mega::AccelerationBuild;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Result, ensure};
use ash::vk;
use std::sync::Arc;

/// Feature probe for standard KHR ray tracing extensions actually enabled on the device.
#[derive(Default)]
pub(crate) struct KhrRayTracingProbe {
    pub khr_rt_enabled: bool,
    pub ray_tracing_pipeline: bool,
    pub invocation_reorder: bool,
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
        let mut f = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut accel)
            .push_next(&mut query);
        unsafe { instance.get_physical_device_features2(physical, &mut f) };
        if accel.acceleration_structure == 0 || query.ray_query == 0 {
            return Self::default();
        }

        // Standard KHR RT is supported — push only the 3 zero-extra-dependency KHR extensions.
        // Only report capabilities for extensions actually enabled on `VkDevice`.
        for name in required {
            device_exts.push(name.as_ptr());
        }

        Self {
            khr_rt_enabled: true,
            ray_tracing_pipeline: false,
            invocation_reorder: false,
        }
    }
}

/// Device-level standard KHR acceleration structure loader and queried capabilities.
pub struct KhrRayTracingDevice {
    pub(crate) accel: ash::khr::acceleration_structure::Device,
    pub(crate) scratch_alignment: u64,
    pub ray_tracing_pipeline: bool,
    pub invocation_reorder: bool,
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
        }
    }
}

/// Immutable triangle topology. Each pose retains the allocation until its own BLAS retires.
#[derive(Clone)]
pub struct KhrBlasIndices {
    buffer: Arc<GpuBuffer>,
    triangle_count: u32,
    max_index: u32,
}

impl KhrBlasIndices {
    pub fn new(d: &Arc<VulkanDevice>, indices: &[u32]) -> Result<Self> {
        ensure!(
            d.rt_khr.is_some(),
            "standard KHR ray tracing unavailable on this device"
        );
        ensure!(
            !indices.is_empty() && indices.len().is_multiple_of(3),
            "KhrBlas requires non-empty triangle index triples"
        );
        let triangle_count = u32::try_from(indices.len() / 3)?;
        let max_index = *indices.iter().max().unwrap();
        let mut buffer = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasIndices",
            std::mem::size_of_val(indices) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::CpuToGpu,
        )?;
        buffer.write_mapped(0, bytemuck::cast_slice(indices))?;
        Ok(Self {
            buffer: Arc::new(buffer),
            triangle_count,
            max_index,
        })
    }

    /// Declare once per shared mesh, regardless of the number of poses using it.
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.buffer.handle, site, false)
    }
}

#[derive(Clone)]
pub(crate) struct KhrBlasBuild {
    dst: vk::AccelerationStructureKHR,
    vertices: u64,
    indices: u64,
    vertex_count: u32,
    triangle_count: u32,
    opaque: bool,
    allow_update: bool,
    update: bool,
    scratch: u64,
    scratch_bytes: u64,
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
        frame.device_address(self.scratch, self.scratch_bytes, site, true)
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
            info = info.src_acceleration_structure(self.dst);
        }
        let range = vk::AccelerationStructureBuildRangeInfoKHR::default()
            .primitive_count(self.triangle_count);
        // VUID-03704 forbids aliasing scratch within one command. Keep one build per call.
        // AccelerationBuild::record emits the AS_BUILD read/write barrier after each call.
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

/// Per-mesh geometry and scratch shared by separately ordered builds with identical flags.
pub struct KhrBlasTemplate(Arc<KhrBlasLayout>);

impl KhrBlasTemplate {
    pub fn new(indices: &KhrBlasIndices, vertex_count: usize, opaque: bool) -> Result<Self> {
        Ok(Self(KhrBlasLayout::new(
            indices.clone(),
            vertex_count,
            opaque,
            true,
        )?))
    }

    /// Audit the workspace only for a submission that builds or refits this mesh variant.
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.0.scratch().handle, site, true)
    }
}

struct KhrBlasLayout {
    indices: KhrBlasIndices,
    vertex_count: u32,
    opaque: bool,
    allow_update: bool,
    storage_bytes: u64,
    scratch_bytes: u64,
    scratch: Option<GpuBuffer>,
}

impl KhrBlasLayout {
    fn new(
        indices: KhrBlasIndices,
        vertex_count: usize,
        opaque: bool,
        allow_update: bool,
    ) -> Result<Arc<Self>> {
        let d = &indices.buffer.device;
        let khr = d.rt_khr.as_ref().expect("KHR-enabled index buffer");
        let vertex_count = u32::try_from(vertex_count)?;
        ensure!(
            indices.max_index < vertex_count,
            "KHR BLAS index {} out of bounds for {vertex_count} vertices",
            indices.max_index
        );

        // vkGetAccelerationStructureBuildSizesKHR ignores vertex addresses.
        let geom = [triangle_geometry(
            0,
            indices.buffer.device_address,
            vertex_count,
            opaque,
        )];
        let build_info = vk::AccelerationStructureBuildGeometryInfoKHR::default()
            .ty(vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL)
            .flags(blas_flags(allow_update))
            .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
            .geometries(&geom);
        let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
        unsafe {
            khr.accel.get_acceleration_structure_build_sizes(
                vk::AccelerationStructureBuildTypeKHR::DEVICE,
                &build_info,
                &[indices.triangle_count],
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
        Ok(Arc::new(Self {
            indices,
            vertex_count,
            opaque,
            allow_update,
            storage_bytes: sizes.acceleration_structure_size,
            scratch_bytes,
            scratch: Some(scratch),
        }))
    }

    fn scratch(&self) -> &GpuBuffer {
        self.scratch.as_ref().expect("scratch retained until build")
    }
}

/// Each pose owns its BLAS and positions until all of its submissions have retired.
pub struct KhrBlas {
    storage: GpuBuffer,
    vertices: GpuBuffer,
    layout: Arc<KhrBlasLayout>,
    handle: vk::AccelerationStructureKHR,
    pub address: u64,
}

impl KhrBlas {
    pub fn build_static(
        d: &Arc<VulkanDevice>,
        positions: &[[f32; 3]],
        indices: &[u32],
        opaque: bool,
    ) -> Result<(Self, AccelerationBuild)> {
        let indices = KhrBlasIndices::new(d, indices)?;
        let layout = KhrBlasLayout::new(indices, positions.len(), opaque, false)?;
        Self::build(layout, positions)
    }

    pub fn build_dynamic(
        template: &KhrBlasTemplate,
        positions: &[[f32; 3]],
    ) -> Result<(Self, AccelerationBuild)> {
        ensure!(
            positions.len() == template.0.vertex_count as usize,
            "KHR pose vertex count {} differs from template {}",
            positions.len(),
            template.0.vertex_count
        );
        Self::build(Arc::clone(&template.0), positions)
    }

    fn build(
        layout: Arc<KhrBlasLayout>,
        positions: &[[f32; 3]],
    ) -> Result<(Self, AccelerationBuild)> {
        let d = &layout.indices.buffer.device;
        let khr = d.rt_khr.as_ref().expect("KHR-enabled index buffer");
        let mut vertices = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasVertices",
            std::mem::size_of_val(positions) as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::CpuToGpu,
        )?;
        vertices.write_mapped(0, bytemuck::cast_slice(positions))?;
        let storage = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasStorage",
            layout.storage_bytes,
            BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let create = vk::AccelerationStructureCreateInfoKHR::default()
            .buffer(vk_buffer(storage.handle))
            .size(layout.storage_bytes)
            .ty(vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL);
        let handle = unsafe { khr.accel.create_acceleration_structure(&create, None) }?;
        let address = unsafe {
            khr.accel.get_acceleration_structure_device_address(
                &vk::AccelerationStructureDeviceAddressInfoKHR::default()
                    .acceleration_structure(handle),
            )
        };
        d.validation.acceleration(handle, storage.handle, "BLAS");

        let blas = Self {
            storage,
            vertices,
            layout,
            handle,
            address,
        };
        let cmd = blas.build_command(false);
        Ok((blas, cmd))
    }

    /// Release the one-shot build scratch buffer of a static (`!allow_update`) BLAS so the caller
    /// can schedule it on `DeferredDeletionQueue` once the initial build frame finishes.
    pub fn take_static_scratch(&mut self) -> Option<GpuBuffer> {
        if self.layout.allow_update {
            return None;
        }
        Arc::get_mut(&mut self.layout)
            .expect("static BLAS owns its layout")
            .scratch
            .take()
    }

    /// The caller must retire all earlier GPU reads before replacing this pose's vertices.
    pub fn refit(&mut self, positions: &[[f32; 3]]) -> Result<AccelerationBuild> {
        ensure!(
            self.layout.allow_update,
            "cannot refit static KhrBlas built without allow_update"
        );
        ensure!(
            positions.len() == self.layout.vertex_count as usize,
            "refit vertex count {} != BLAS vertex count {}",
            positions.len(),
            self.layout.vertex_count
        );
        self.vertices
            .write_mapped(0, bytemuck::cast_slice(positions))?;
        Ok(self.build_command(true))
    }

    fn build_command(&self, update: bool) -> AccelerationBuild {
        let scratch = self.layout.scratch();
        let khr = scratch.device.rt_khr.as_ref().expect("KHR-enabled BLAS");
        AccelerationBuild::khr_blas(KhrBlasBuild {
            dst: self.handle,
            vertices: self.vertices.device_address,
            indices: self.index_address(),
            vertex_count: self.layout.vertex_count,
            triangle_count: self.layout.indices.triangle_count,
            opaque: self.layout.opaque,
            allow_update: self.layout.allow_update,
            update,
            scratch: scratch
                .device_address
                .next_multiple_of(khr.scratch_alignment),
            scratch_bytes: self.layout.scratch_bytes,
        })
    }

    pub fn vertex_count(&self) -> u32 {
        self.layout.vertex_count
    }

    pub fn vertex_address(&self) -> u64 {
        self.vertices.device_address
    }

    pub fn index_address(&self) -> u64 {
        self.layout.indices.buffer.device_address
    }

    /// Dynamic mesh owners audit shared indices and scratch independently of the pose count.
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.vertices.handle, site, false)?;
        if !self.layout.allow_update {
            self.layout.indices.declare(frame, site)?;
            if let Some(scratch) = &self.layout.scratch {
                frame.audit_buffer(scratch.handle, site, true)?;
            }
        }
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
    use crate::{DeferredDeletionQueue, ResourceSite, ResourceValidation};
    use engine_rhi::{DescriptorSetHandle, RayTracingBackend, RayTracingTier, ResourceSiteDesc};

    #[test]
    fn standard_khr_blas_build_refit_and_tlas_on_gpu() -> Result<()> {
        let validation = ResourceValidation::capture();
        let device = VulkanDevice::with_diagnostics(false, Default::default(), validation.clone())?;
        let caps = device.ray_tracing_capabilities();
        if !caps.supports_standard_khr() {
            return Ok(());
        }
        assert!(caps.tier() >= RayTracingTier::StandardKhr);

        let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let indices = KhrBlasIndices::new(&device, &[0, 1, 2])?;
        assert!(KhrBlasTemplate::new(&indices, 2, true).is_err());
        let template = KhrBlasTemplate::new(&indices, positions.len(), true)?;
        assert!(KhrBlas::build_dynamic(&template, &positions[..2]).is_err());
        let (mut blas, build_cmd) = KhrBlas::build_dynamic(&template, &positions)?;
        let (other, other_cmd) = KhrBlas::build_dynamic(&template, &positions)?;
        assert_ne!(blas.address, 0);
        assert_ne!(blas.address, other.address);
        assert_eq!(blas.index_address(), other.index_address());
        assert_ne!(blas.vertex_address(), other.vertex_address());
        assert_eq!(blas.layout.scratch().handle, other.layout.scratch().handle);
        assert!(blas.take_static_scratch().is_none());

        let mut frame = validation.frame(1, DescriptorSetHandle::null()).unwrap();
        let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
        indices.declare(frame.as_mut(), site)?;
        template.declare(frame.as_mut(), site)?;
        blas.declare(frame.as_mut(), site)?;
        other.declare(frame.as_mut(), site)?;
        let allocation = Arc::downgrade(&indices.buffer);
        let shared_layout = Arc::downgrade(&template.0);
        drop(template);
        drop(indices);
        let build_site = ResourceSite::new("RHI", "KhrBlasBuild", "Compute");
        build_cmd.validate(&mut frame, build_site)?;
        other_cmd.validate(&mut frame, build_site)?;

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
            other_cmd.record(&device, cmd);
            top_cmd.record(&device, cmd);
        })?;
        assert_ne!(tlas.as_ref().unwrap().address, 0);
        drop(tlas);

        // Retiring one pose must leave the other pose's topology usable by a real refit.
        drop(other);
        let deformed = [[0.0, 0.25, 0.0], [1.0, 0.25, 0.0], [0.0, 1.25, 0.0]];
        let refit_cmd = blas.refit(&deformed)?;
        refit_cmd.validate(&mut frame, build_site)?;
        device.immediate_submit_raw(|cmd| {
            refit_cmd.record(&device, cmd);
        })?;
        let deferred = DeferredDeletionQueue::default();
        deferred.push(2, blas);
        deferred.collect(1);
        assert!(allocation.upgrade().is_some());
        assert!(shared_layout.upgrade().is_some());
        deferred.collect(2);
        assert!(allocation.upgrade().is_none());
        assert!(shared_layout.upgrade().is_none());
        drop(device);
        validation.finish()
    }
}
