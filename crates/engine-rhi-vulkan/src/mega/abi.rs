//! VK_NV_cluster_acceleration_structure revision 4 Vulkan ABI definitions and device loader.

use crate::device::has_extension;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Context, Result};
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::{
    ffi::{CStr, c_void},
    sync::Arc,
};

pub(super) const NV_BASE: i32 = 1_000_569_000;
const EXT: &CStr = c"VK_NV_cluster_acceleration_structure";

#[repr(C)]
pub(crate) struct Features {
    ty: i32,
    next: *mut c_void,
    enabled: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceFeatures2 for Features {}
impl Features {
    pub fn new() -> Self {
        Self {
            ty: NV_BASE,
            next: std::ptr::null_mut(),
            enabled: 0,
        }
    }
    pub fn probe(
        &mut self,
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        available: &[vk::ExtensionProperties],
        names: &mut Vec<*const i8>,
    ) -> bool {
        if !has_extension(available, EXT) {
            return false;
        }
        let mut f = vk::PhysicalDeviceFeatures2::default().push_next(self);
        unsafe { instance.get_physical_device_features2(physical, &mut f) };
        self.next = std::ptr::null_mut();
        if self.enabled == 0 {
            return false;
        }
        names.push(EXT.as_ptr());
        true
    }
}

#[repr(C)]
struct Properties {
    ty: i32,
    next: *mut c_void,
    vertices: u32,
    triangles: u32,
    scratch: u32,
    cluster: u32,
    template: u32,
    blas: u32,
    bounds: u32,
    geometry: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceProperties2 for Properties {}

#[repr(C)]
struct TriangleInput {
    ty: i32,
    next: *const c_void,
    format: vk::Format,
    geometry: u32,
    unique: u32,
    triangles: u32,
    vertices: u32,
    total_triangles: u32,
    total_vertices: u32,
    truncate: u32,
}
#[repr(C)]
struct BottomInput {
    ty: i32,
    next: *const c_void,
    total: u32,
    per_blas: u32,
}
#[repr(C)]
pub(super) struct Input {
    ty: i32,
    next: *const c_void,
    count: u32,
    flags: vk::BuildAccelerationStructureFlagsKHR,
    op: u32,
    mode: u32,
    params: *const c_void,
}
#[repr(C)]
pub(super) struct Commands {
    pub(super) ty: i32,
    pub(super) next: *const c_void,
    pub(super) input: Input,
    pub(super) implicit: u64,
    pub(super) scratch: u64,
    pub(super) destinations: vk::StridedDeviceAddressRegionKHR,
    pub(super) sizes: vk::StridedDeviceAddressRegionKHR,
    pub(super) sources: vk::StridedDeviceAddressRegionKHR,
    pub(super) count_address: u64,
    pub(super) resolution: u32,
}
type Sizes = unsafe extern "system" fn(
    vk::Device,
    *const Input,
    *mut vk::AccelerationStructureBuildSizesInfoKHR<'_>,
);
type Record = unsafe extern "system" fn(vk::CommandBuffer, *const Commands);

pub struct MegaDevice {
    sizes: Sizes,
    pub(super) record: Record,
    pub(super) alignment: u64,
    pub(super) scratch_alignment: u64,
    pub max_triangles: u32,
    pub max_vertices: u32,
}
impl MegaDevice {
    pub(crate) fn load(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Result<Self> {
        let mut p = Properties {
            ty: NV_BASE + 1,
            ..unsafe { std::mem::zeroed() }
        };
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut p)
            .push_next(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        let get = |name: &CStr| {
            unsafe { instance.get_device_proc_addr(device.handle(), name.as_ptr()) }
                .with_context(|| format!("missing {name:?}"))
        };
        // The extensions and feature bits were checked before device creation.
        let sizes = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), Sizes>(get(
                c"vkGetClusterAccelerationStructureBuildSizesNV",
            )?)
        };
        let record = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), Record>(get(
                c"vkCmdBuildClusterAccelerationStructureIndirectNV",
            )?)
        };
        Ok(Self {
            sizes,
            record,
            alignment: u64::from(p.cluster.max(p.template).max(p.blas).max(256)),
            scratch_alignment: u64::from(
                p.scratch
                    .max(khr.min_acceleration_structure_scratch_offset_alignment)
                    .max(1),
            ),
            max_vertices: p.vertices,
            max_triangles: p.triangles,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) op: u32,
    pub(super) count: u32,
    pub(super) max_tri: u32,
    pub(super) max_vert: u32,
    pub(super) total_tri: u32,
    pub(super) total_vert: u32,
    pub(super) fast_build: bool,
}
impl Limits {
    pub(super) fn with_input<T>(&self, call: impl FnOnce(Input) -> T) -> T {
        let tri = TriangleInput {
            ty: NV_BASE + 3,
            next: std::ptr::null(),
            format: vk::Format::R32G32B32_SFLOAT,
            geometry: 0,
            unique: 1,
            triangles: self.max_tri,
            vertices: self.max_vert,
            total_triangles: self.total_tri,
            total_vertices: self.total_vert,
            truncate: 0,
        };
        let bottom = BottomInput {
            ty: NV_BASE + 2,
            next: std::ptr::null(),
            total: self.total_tri,
            per_blas: self.max_tri,
        };
        call(Input {
            ty: NV_BASE + 5,
            next: std::ptr::null(),
            count: self.count,
            flags: if self.fast_build {
                vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
            } else {
                vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
            },
            op: self.op,
            mode: 1,
            params: if self.op == 1 {
                std::ptr::from_ref(&bottom).cast()
            } else {
                std::ptr::from_ref(&tri).cast()
            },
        })
    }
    pub(super) fn sizes(
        self,
        d: &VulkanDevice,
    ) -> vk::AccelerationStructureBuildSizesInfoKHR<'static> {
        let mut s = vk::AccelerationStructureBuildSizesInfoKHR::default();
        self.with_input(|info| unsafe {
            (d.mega.as_ref().unwrap().sizes)(d.device.handle(), &info, &mut s)
        });
        s
    }
    pub(super) fn single(self) -> Self {
        Self {
            count: 1,
            total_tri: self.max_tri,
            total_vert: self.max_vert,
            ..self
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub(super) struct Template {
    pub(super) id: u32,
    pub(super) flags: u32,
    pub(super) counts: u32,
    pub(super) geometry: u32,
    pub(super) index_stride: u16,
    pub(super) vertex_stride: u16,
    pub(super) geo_stride: u16,
    pub(super) micro_stride: u16,
    pub(super) indices: u64,
    pub(super) vertices: u64,
    pub(super) geometry_buffer: u64,
    pub(super) micromap: u64,
    pub(super) micro_indices: u64,
    pub(super) bounds: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub(super) struct Instantiate {
    pub(super) id: u32,
    pub(super) geometry: u32,
    pub(super) template: u64,
    pub(super) vertices: u64,
    pub(super) stride: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub(super) struct Bottom {
    pub(super) count: u32,
    pub(super) stride: u32,
    pub(super) clusters: u64,
}
const _: () = assert!(
    size_of::<Template>() == 72 && size_of::<Instantiate>() == 32 && size_of::<Bottom>() == 16
);

pub(super) fn storage(
    d: &Arc<VulkanDevice>,
    bytes: u64,
    name: &str,
    alignment: u64,
) -> Result<GpuBuffer> {
    GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        bytes + alignment,
        BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuOnly,
    )
}

pub(super) fn upload<T: Pod>(d: &Arc<VulkanDevice>, name: &str, items: &[T]) -> Result<GpuBuffer> {
    let mut b = GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        std::mem::size_of_val(items) as u64,
        BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    b.write_mapped(0, bytemuck::cast_slice(items))?;
    Ok(b)
}
