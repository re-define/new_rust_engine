//! Top-level acceleration structure (`RayTopLevel`) and instance records (`RayInstance`).

use super::abi::storage;
use super::build::{AccelerationBuild, Build, TopBuild};
use crate::convert::vk_buffer;
use crate::{
    BufferUsage, DeferredDeletionQueue, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice,
};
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

pub(super) fn top_info_with_mode<'a>(
    geometry: &'a [vk::AccelerationStructureGeometryKHR<'a>],
    mode: vk::BuildAccelerationStructureModeKHR,
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(vk::AccelerationStructureTypeKHR::TOP_LEVEL)
        .mode(mode)
        .flags(
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
                | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE,
        )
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

/// Opaque refit-source handle encapsulating `VkAccelerationStructureKHR` for callers
/// outside `engine-rhi-vulkan`.
#[derive(Clone, Copy)]
pub struct TlasRefitHandle(vk::AccelerationStructureKHR);

pub struct RayTopLevel {
    storage: GpuBuffer,
    scratch: GpuBuffer,
    input: Option<GpuBuffer>,
    handle: vk::AccelerationStructureKHR,
    pub address: u64,
    capacity: usize,
    pub built_count: Option<u32>,
}

impl RayTopLevel {
    fn ensure_allocated(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        min_capacity: usize,
        allocate_cpu_input: bool,
    ) -> Result<Option<Self>> {
        let khr = d.rt_khr.as_ref().context("ray queries unavailable")?;
        let needs_realloc = slot
            .as_ref()
            .is_none_or(|s| s.capacity < min_capacity || (allocate_cpu_input && s.input.is_none()));
        if !needs_realloc {
            return Ok(None);
        }
        let capacity = min_capacity.max(1).next_power_of_two();
        let input = if allocate_cpu_input {
            Some(GpuBuffer::new(
                d.clone(),
                MemoryClass::RayTracing,
                "TLAS instances",
                (capacity * size_of::<RayInstance>()) as u64,
                BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::CpuToGpu,
            )?)
        } else {
            None
        };
        let dummy_addr = input.as_ref().map_or(0, |b| b.device_address);
        let geometry = [instance_geometry(dummy_addr)];
        let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
        unsafe {
            khr.accel.get_acceleration_structure_build_sizes(
                vk::AccelerationStructureBuildTypeKHR::DEVICE,
                &top_info_with_mode(&geometry, vk::BuildAccelerationStructureModeKHR::BUILD),
                Some(&[capacity as u32]),
                &mut sizes,
            )
        };
        let scratch_bytes = sizes.build_scratch_size.max(sizes.update_scratch_size);
        let scratch = storage(d, scratch_bytes, "TLAS scratch", khr.scratch_alignment)?;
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
        d.validation
            .acceleration(handle, storage_buf.handle, "TLAS");
        let replaced = slot.replace(Self {
            input,
            scratch,
            storage: storage_buf,
            handle,
            address,
            capacity,
            built_count: None,
        });
        Ok(replaced)
    }

    /// CPU-uploaded TLAS build (used by tests, standard KHR fallback, and far-field TLAS).
    pub fn prepare(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        items: &[RayInstance],
    ) -> Result<AccelerationBuild> {
        let khr = d.rt_khr.as_ref().context("ray queries unavailable")?;
        let _ = Self::ensure_allocated(d, slot, items.len(), true)?;
        let s = slot.as_mut().unwrap();
        let input = s.input.as_mut().unwrap();
        input.write_mapped(0, bytemuck::cast_slice(items))?;
        let count = items.len() as u32;
        s.built_count = Some(count);
        Ok(AccelerationBuild(Build::Scene(TopBuild {
            src: vk::AccelerationStructureKHR::null(),
            dst: s.handle,
            count,
            instances: input.device_address,
            scratch: s
                .scratch
                .device_address
                .next_multiple_of(khr.scratch_alignment),
            update: false,
        })))
    }

    /// GPU-resident TLAS build or in-place `UPDATE` (Refit) consuming a `GpuOnly`
    /// compacted `RayInstance[]` device buffer with zero CPU memcpy over PCIe!
    ///
    /// When `refit_from` is `Some((src_handle, src_count))` and `src_count == count > 0`,
    /// emits `VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR` from `src_handle` into `slot`.
    /// Any replaced TLAS allocation is retired safely through `deletions` at `retire_tl`.
    pub fn prepare_from_gpu_buffer(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        instances_bda: u64,
        count: u32,
        refit_from: Option<(TlasRefitHandle, u32)>,
        retire_tl: u64,
        deletions: &DeferredDeletionQueue,
    ) -> Result<(AccelerationBuild, bool)> {
        let khr = d.rt_khr.as_ref().context("ray queries unavailable")?;
        if let Some(old) = Self::ensure_allocated(d, slot, count as usize, false)? {
            deletions.push(retire_tl, old);
        }
        let s = slot.as_mut().unwrap();
        let (src, update) = match refit_from {
            Some((TlasRefitHandle(src_handle), src_count))
                if count > 0
                    && src_count == count
                    && src_handle != vk::AccelerationStructureKHR::null() =>
            {
                (src_handle, true)
            }
            _ => (vk::AccelerationStructureKHR::null(), false),
        };
        s.built_count = Some(count);
        Ok((
            AccelerationBuild(Build::Scene(TopBuild {
                src,
                dst: s.handle,
                count,
                instances: instances_bda,
                scratch: s
                    .scratch
                    .device_address
                    .next_multiple_of(khr.scratch_alignment),
                update,
            })),
            update,
        ))
    }

    #[inline]
    pub fn refit_source(&self) -> Option<(TlasRefitHandle, u32)> {
        self.built_count.map(|c| (TlasRefitHandle(self.handle), c))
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
