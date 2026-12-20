//! Top-level acceleration structure (`RayTopLevel`) and instance records (`RayInstance`).

use super::abi::storage;
use super::build::{AccelerationBuild, Build, TopBuild};
use crate::convert::vk_buffer;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Context, Result};
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

pub(super) fn instance_geometry(address: u64) -> vk::AccelerationStructureGeometryKHR<'static> {
    let data = vk::AccelerationStructureGeometryInstancesDataKHR::default().data(
        vk::DeviceOrHostAddressConstKHR {
            device_address: address,
        },
    );
    vk::AccelerationStructureGeometryKHR::default()
        .geometry_type(vk::GeometryTypeKHR::INSTANCES)
        .geometry(vk::AccelerationStructureGeometryDataKHR { instances: data })
}

pub(super) fn top_info<'a>(
    geometry: &'a [vk::AccelerationStructureGeometryKHR<'a>],
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(vk::AccelerationStructureTypeKHR::TOP_LEVEL)
        .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
        .flags(vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE)
        .geometries(geometry)
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct RayInstance {
    pub transform: [f32; 12],
    pub id_and_mask: u32,
    pub flags: u32,
    pub blas: u64,
}
const _: () =
    assert!(size_of::<RayInstance>() == size_of::<vk::AccelerationStructureInstanceKHR>());

pub struct RayTopLevel {
    storage: GpuBuffer,
    scratch: GpuBuffer,
    input: GpuBuffer,
    handle: vk::AccelerationStructureKHR,
    pub address: u64,
    capacity: usize,
}
impl RayTopLevel {
    pub fn prepare(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        items: &[RayInstance],
    ) -> Result<AccelerationBuild> {
        let khr = d.rt_khr.as_ref().context("ray queries unavailable")?;
        if slot.as_ref().is_none_or(|s| s.capacity < items.len()) {
            let capacity = items.len().max(1).next_power_of_two();
            let input = GpuBuffer::new(
                d.clone(),
                MemoryClass::RayTracing,
                "TLAS instances",
                (capacity * size_of::<RayInstance>()) as u64,
                BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::CpuToGpu,
            )?;
            let geometry = [instance_geometry(input.device_address)];
            let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
            unsafe {
                khr.accel.get_acceleration_structure_build_sizes(
                    vk::AccelerationStructureBuildTypeKHR::DEVICE,
                    &top_info(&geometry),
                    &[capacity as u32],
                    &mut sizes,
                )
            };
            let scratch = storage(
                d,
                sizes.build_scratch_size,
                "TLAS scratch",
                khr.scratch_alignment,
            )?;
            let storage_buf = storage(d, sizes.acceleration_structure_size, "TLAS", 0)?;
            let create = vk::AccelerationStructureCreateInfoKHR::default()
                .buffer(vk_buffer(storage_buf.handle))
                .size(sizes.acceleration_structure_size)
                .ty(vk::AccelerationStructureTypeKHR::TOP_LEVEL);
            let handle = unsafe { khr.accel.create_acceleration_structure(&create, None) }?;
            let address = unsafe {
                khr.accel.get_acceleration_structure_device_address(
                    &vk::AccelerationStructureDeviceAddressInfoKHR::default()
                        .acceleration_structure(handle),
                )
            };
            d.validation.acceleration(handle, storage_buf.handle);
            *slot = Some(Self {
                input,
                scratch,
                storage: storage_buf,
                handle,
                address,
                capacity,
            });
        }
        let s = slot.as_mut().unwrap();
        s.input.write_mapped(0, bytemuck::cast_slice(items))?;
        Ok(AccelerationBuild(Build::Scene(TopBuild {
            dst: s.handle,
            count: items.len() as u32,
            instances: s.input.device_address,
            scratch: s
                .scratch
                .device_address
                .next_multiple_of(khr.scratch_alignment),
        })))
    }
}
impl Drop for RayTopLevel {
    fn drop(&mut self) {
        self.storage.device.release_acceleration(self.handle);
        if let Some(khr) = self.storage.device.rt_khr.as_ref() {
            unsafe { khr.accel.destroy_acceleration_structure(self.handle, None) };
        }
    }
}
