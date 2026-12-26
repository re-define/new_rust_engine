//! `VK_NV_cluster_acceleration_structure` revision 4 Vulkan ABI definitions and device loader.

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

/// `VkClusterAccelerationStructureTypeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterType {
    ClustersBottomLevel = 0,
    TriangleCluster = 1,
    TriangleClusterTemplate = 2,
}

/// `VkClusterAccelerationStructureOpTypeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterOp {
    MoveObjects = 0,
    BuildClustersBottomLevel = 1,
    BuildTriangleCluster = 2,
    BuildTriangleClusterTemplate = 3,
    InstantiateTriangleCluster = 4,
}

/// `VkClusterAccelerationStructureOpModeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterOpMode {
    ImplicitDestinations = 0,
    ExplicitDestinations = 1,
    ComputeSizes = 2,
}

/// Returned build-size query (backend-agnostic wrapper over `VkAccelerationStructureBuildSizesInfoKHR`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ClusterBuildSizes {
    pub acceleration_structure_size: u64,
    pub update_scratch_size: u64,
    pub build_scratch_size: u64,
}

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
struct MoveObjectsInput {
    ty: i32,
    next: *const c_void,
    cluster_type: u32,
    no_move_overlap: u32,
    max_moved_bytes: u64,
}
const _: () = assert!(size_of::<MoveObjectsInput>() == 32);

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
    pub alignment: u64,
    pub cluster_alignment: u64,
    pub template_alignment: u64,
    pub blas_alignment: u64,
    pub scratch_alignment: u64,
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
        let cluster_alignment = u64::from(p.cluster.max(128));
        let template_alignment = u64::from(p.template.max(128));
        let blas_alignment = u64::from(p.blas.max(128));
        let alignment = cluster_alignment
            .max(template_alignment)
            .max(blas_alignment)
            .max(256);
        Ok(Self {
            sizes,
            record,
            alignment,
            cluster_alignment,
            template_alignment,
            blas_alignment,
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

/// Complete operation & ceiling descriptor for `vkGetClusterAccelerationStructureBuildSizesNV`
/// and `vkCmdBuildClusterAccelerationStructureIndirectNV`.
#[derive(Clone, Copy, Debug)]
pub struct ClusterBuildLimits {
    pub op: ClusterOp,
    pub mode: ClusterOpMode,
    pub count: u32,
    /// Triangle ops: max triangles per cluster. Bottom-level ops: max clusters per BLAS.
    pub max_tri: u32,
    pub max_vert: u32,
    /// Triangle ops: total triangles across batch. Bottom-level ops: total clusters across batch.
    pub total_tri: u32,
    pub total_vert: u32,
    /// Only used when `op == ClusterOp::MoveObjects`.
    pub move_type: ClusterType,
    pub move_no_overlap: bool,
    pub max_moved_bytes: u64,
    pub fast_build: bool,
}

impl ClusterBuildLimits {
    pub const fn triangle_clusters(
        op: ClusterOp,
        mode: ClusterOpMode,
        count: u32,
        max_tri_vert: [u32; 2],
        total_tri_vert: [u32; 2],
        fast_build: bool,
    ) -> Self {
        Self {
            op,
            mode,
            count,
            max_tri: max_tri_vert[0],
            max_vert: max_tri_vert[1],
            total_tri: total_tri_vert[0],
            total_vert: total_tri_vert[1],
            move_type: ClusterType::TriangleCluster,
            move_no_overlap: true,
            max_moved_bytes: 0,
            fast_build,
        }
    }

    pub const fn bottom_level(
        mode: ClusterOpMode,
        blas_count: u32,
        max_clusters_per_blas: u32,
        total_clusters: u32,
        fast_build: bool,
    ) -> Self {
        Self {
            op: ClusterOp::BuildClustersBottomLevel,
            mode,
            count: blas_count,
            max_tri: max_clusters_per_blas,
            max_vert: 0,
            total_tri: total_clusters,
            total_vert: 0,
            move_type: ClusterType::ClustersBottomLevel,
            move_no_overlap: true,
            max_moved_bytes: 0,
            fast_build,
        }
    }

    pub const fn move_objects(
        cluster_type: ClusterType,
        count: u32,
        max_moved_bytes: u64,
        no_move_overlap: bool,
    ) -> Self {
        Self {
            op: ClusterOp::MoveObjects,
            mode: ClusterOpMode::ExplicitDestinations,
            count,
            max_tri: 0,
            max_vert: 0,
            total_tri: 0,
            total_vert: 0,
            move_type: cluster_type,
            move_no_overlap: no_move_overlap,
            max_moved_bytes,
            fast_build: false,
        }
    }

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
        let mv = MoveObjectsInput {
            ty: NV_BASE + 4,
            next: std::ptr::null(),
            cluster_type: self.move_type as u32,
            no_move_overlap: u32::from(self.move_no_overlap),
            max_moved_bytes: self.max_moved_bytes,
        };
        let params: *const c_void = match self.op {
            ClusterOp::MoveObjects => std::ptr::from_ref(&mv).cast(),
            ClusterOp::BuildClustersBottomLevel => std::ptr::from_ref(&bottom).cast(),
            ClusterOp::BuildTriangleCluster
            | ClusterOp::BuildTriangleClusterTemplate
            | ClusterOp::InstantiateTriangleCluster => std::ptr::from_ref(&tri).cast(),
        };
        let flags = if self.op == ClusterOp::MoveObjects {
            vk::BuildAccelerationStructureFlagsKHR::empty()
        } else if self.fast_build {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
        } else {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
        };
        call(Input {
            ty: NV_BASE + 5,
            next: std::ptr::null(),
            count: self.count,
            flags,
            op: self.op as u32,
            mode: self.mode as u32,
            params,
        })
    }

    pub fn build_sizes(self, d: &VulkanDevice) -> ClusterBuildSizes {
        let s = self.sizes(d);
        ClusterBuildSizes {
            acceleration_structure_size: s.acceleration_structure_size,
            update_scratch_size: s.update_scratch_size,
            build_scratch_size: s.build_scratch_size,
        }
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

    pub const fn single(self) -> Self {
        Self {
            count: 1,
            total_tri: self.max_tri,
            total_vert: self.max_vert,
            ..self
        }
    }
}

/// `VkClusterAccelerationStructureBuildTriangleClusterInfoNV` (64 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct TriangleClusterInfo {
    pub id: u32,
    pub flags: u32,
    pub counts: u32,
    pub geometry: u32,
    pub index_stride: u16,
    pub vertex_stride: u16,
    pub geo_stride: u16,
    pub micro_stride: u16,
    pub indices: u64,
    pub vertices: u64,
    pub geometry_buffer: u64,
    pub micromap: u64,
    pub micro_indices: u64,
}

/// `VkClusterAccelerationStructureBuildTriangleClusterTemplateInfoNV` (72 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct Template {
    pub id: u32,
    pub flags: u32,
    pub counts: u32,
    pub geometry: u32,
    pub index_stride: u16,
    pub vertex_stride: u16,
    pub geo_stride: u16,
    pub micro_stride: u16,
    pub indices: u64,
    pub vertices: u64,
    pub geometry_buffer: u64,
    pub micromap: u64,
    pub micro_indices: u64,
    pub bounds: u64,
}

/// `VkClusterAccelerationStructureInstantiateClusterInfoNV` (32 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct Instantiate {
    pub id: u32,
    pub geometry: u32,
    pub template: u64,
    pub vertices: u64,
    pub stride: u64,
}

/// `VkClusterAccelerationStructureBuildClustersBottomLevelInfoNV` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct Bottom {
    pub count: u32,
    pub stride: u32,
    pub clusters: u64,
}

/// `VkClusterAccelerationStructureMoveObjectsInfoNV` (8 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct MoveObjectsInfo {
    pub src_as: u64,
}

const _: () = assert!(
    size_of::<TriangleClusterInfo>() == 64
        && size_of::<Template>() == 72
        && size_of::<Instantiate>() == 32
        && size_of::<Bottom>() == 16
        && size_of::<MoveObjectsInfo>() == 8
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
