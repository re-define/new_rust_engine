//! `VK_NV_cluster_acceleration_structure` device loader and build-limit builders using `ash::nv`.

use crate::device::has_extension;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::Result;
use ash::vk::{self, TaggedStructure as _};
use std::sync::Arc;

/// Byte stride of `VkClusterAccelerationStructureBuildTriangleClusterInfoNV` (64 B).
pub const TRIANGLE_CLUSTER_INFO_BYTES: usize =
    size_of::<vk::ClusterAccelerationStructureBuildTriangleClusterInfoNV>();
/// Byte stride of `VkClusterAccelerationStructureBuildTriangleClusterTemplateInfoNV` (72 B).
pub const CLUSTER_TEMPLATE_INFO_BYTES: usize =
    size_of::<vk::ClusterAccelerationStructureBuildTriangleClusterTemplateInfoNV>();
/// Byte stride of `VkClusterAccelerationStructureInstantiateClusterInfoNV` (32 B).
pub const INSTANTIATE_CLUSTER_INFO_BYTES: usize =
    size_of::<vk::ClusterAccelerationStructureInstantiateClusterInfoNV>();
/// Byte stride of `VkClusterAccelerationStructureBuildClustersBottomLevelInfoNV` (16 B).
pub const CLUSTERS_BOTTOM_LEVEL_INFO_BYTES: usize =
    size_of::<vk::ClusterAccelerationStructureBuildClustersBottomLevelInfoNV>();
/// Byte stride of `VkClusterAccelerationStructureMoveObjectsInfoNV` (8 B).
pub const MOVE_OBJECTS_INFO_BYTES: usize =
    size_of::<vk::ClusterAccelerationStructureMoveObjectsInfoNV>();

const _: () = assert!(
    TRIANGLE_CLUSTER_INFO_BYTES == 64
        && CLUSTER_TEMPLATE_INFO_BYTES == 72
        && INSTANTIATE_CLUSTER_INFO_BYTES == 32
        && CLUSTERS_BOTTOM_LEVEL_INFO_BYTES == 16
        && MOVE_OBJECTS_INFO_BYTES == 8
);

/// `VkClusterAccelerationStructureTypeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterType {
    ClustersBottomLevel = 0,
    TriangleCluster = 1,
    TriangleClusterTemplate = 2,
}

impl ClusterType {
    const fn to_vk(self) -> vk::ClusterAccelerationStructureTypeNV {
        match self {
            Self::ClustersBottomLevel => {
                vk::ClusterAccelerationStructureTypeNV::CLUSTERS_BOTTOM_LEVEL
            }
            Self::TriangleCluster => vk::ClusterAccelerationStructureTypeNV::TRIANGLE_CLUSTER,
            Self::TriangleClusterTemplate => {
                vk::ClusterAccelerationStructureTypeNV::TRIANGLE_CLUSTER_TEMPLATE
            }
        }
    }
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

impl ClusterOp {
    const fn to_vk(self) -> vk::ClusterAccelerationStructureOpTypeNV {
        match self {
            Self::MoveObjects => vk::ClusterAccelerationStructureOpTypeNV::MOVE_OBJECTS,
            Self::BuildClustersBottomLevel => {
                vk::ClusterAccelerationStructureOpTypeNV::BUILD_CLUSTERS_BOTTOM_LEVEL
            }
            Self::BuildTriangleCluster => {
                vk::ClusterAccelerationStructureOpTypeNV::BUILD_TRIANGLE_CLUSTER
            }
            Self::BuildTriangleClusterTemplate => {
                vk::ClusterAccelerationStructureOpTypeNV::BUILD_TRIANGLE_CLUSTER_TEMPLATE
            }
            Self::InstantiateTriangleCluster => {
                vk::ClusterAccelerationStructureOpTypeNV::INSTANTIATE_TRIANGLE_CLUSTER
            }
        }
    }
}

/// `VkClusterAccelerationStructureOpModeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterOpMode {
    ImplicitDestinations = 0,
    ExplicitDestinations = 1,
}

impl ClusterOpMode {
    const fn to_vk(self) -> vk::ClusterAccelerationStructureOpModeNV {
        match self {
            Self::ImplicitDestinations => {
                vk::ClusterAccelerationStructureOpModeNV::IMPLICIT_DESTINATIONS
            }
            Self::ExplicitDestinations => {
                vk::ClusterAccelerationStructureOpModeNV::EXPLICIT_DESTINATIONS
            }
        }
    }
}

/// Returned build-size query (backend-agnostic wrapper over `VkAccelerationStructureBuildSizesInfoKHR`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ClusterBuildSizes {
    pub acceleration_structure_size: u64,
    pub build_scratch_size: u64,
}

pub(crate) fn probe_cluster_acceleration(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    available: &[vk::ExtensionProperties],
    names: &mut Vec<*const i8>,
) -> bool {
    let ext_name = ash::nv::cluster_acceleration_structure::NAME;
    if !has_extension(available, ext_name) {
        return false;
    }
    let mut feat = vk::PhysicalDeviceClusterAccelerationStructureFeaturesNV::default();
    let mut f = vk::PhysicalDeviceFeatures2::default().push(&mut feat);
    unsafe { instance.get_physical_device_features2(physical, &mut f) };
    if feat.cluster_acceleration_structure == vk::FALSE {
        return false;
    }
    names.push(ext_name.as_ptr());
    true
}

pub struct MegaDevice {
    pub(super) ext: ash::nv::cluster_acceleration_structure::Device,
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
    ) -> Self {
        let mut p = vk::PhysicalDeviceClusterAccelerationStructurePropertiesNV::default();
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push(&mut p)
            .push(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        let ext = ash::nv::cluster_acceleration_structure::Device::load(instance, device);
        Self {
            ext,
            cluster_alignment: u64::from(p.cluster_byte_alignment.max(128)),
            template_alignment: u64::from(p.cluster_template_byte_alignment.max(128)),
            blas_alignment: u64::from(p.cluster_bottom_level_byte_alignment.max(128)),
            scratch_alignment: u64::from(
                p.cluster_scratch_byte_alignment
                    .max(khr.min_acceleration_structure_scratch_offset_alignment)
                    .max(1),
            ),
            max_vertices: p.max_vertices_per_cluster,
            max_triangles: p.max_triangles_per_cluster,
        }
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

    pub(super) fn with_input<T>(
        &self,
        call: impl FnOnce(vk::ClusterAccelerationStructureInputInfoNV<'_>) -> T,
    ) -> T {
        let mut tri = vk::ClusterAccelerationStructureTriangleClusterInputNV::default()
            .vertex_format(vk::Format::R32G32B32_SFLOAT)
            .max_geometry_index_value(0)
            .max_cluster_unique_geometry_count(1)
            .max_cluster_triangle_count(self.max_tri)
            .max_cluster_vertex_count(self.max_vert)
            .max_total_triangle_count(self.total_tri)
            .max_total_vertex_count(self.total_vert)
            .min_position_truncate_bit_count(0);
        let mut bottom = vk::ClusterAccelerationStructureClustersBottomLevelInputNV::default()
            .max_total_cluster_count(self.total_tri)
            .max_cluster_count_per_acceleration_structure(self.max_tri);
        let mut mv = vk::ClusterAccelerationStructureMoveObjectsInputNV::default()
            .ty(self.move_type.to_vk())
            .no_move_overlap(self.move_no_overlap)
            .max_moved_bytes(self.max_moved_bytes);
        let op_input = match self.op {
            ClusterOp::MoveObjects => vk::ClusterAccelerationStructureOpInputNV {
                p_move_objects: &mut mv,
            },
            ClusterOp::BuildClustersBottomLevel => vk::ClusterAccelerationStructureOpInputNV {
                p_clusters_bottom_level: &mut bottom,
            },
            ClusterOp::BuildTriangleCluster
            | ClusterOp::BuildTriangleClusterTemplate
            | ClusterOp::InstantiateTriangleCluster => vk::ClusterAccelerationStructureOpInputNV {
                p_triangle_clusters: &mut tri,
            },
        };
        let flags = if self.op == ClusterOp::MoveObjects {
            vk::BuildAccelerationStructureFlagsKHR::empty()
        } else if self.fast_build {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
        } else {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
        };
        let info = vk::ClusterAccelerationStructureInputInfoNV::default()
            .max_acceleration_structure_count(self.count)
            .flags(flags)
            .op_type(self.op.to_vk())
            .op_mode(self.mode.to_vk())
            .op_input(op_input);
        call(info)
    }

    pub fn build_sizes(self, d: &VulkanDevice) -> ClusterBuildSizes {
        let ext = d.mega.as_ref().expect("enabled cluster acceleration");
        let mut s = vk::AccelerationStructureBuildSizesInfoKHR::default();
        self.with_input(|info| unsafe {
            ext.ext
                .get_cluster_acceleration_structure_build_sizes(&info, &mut s);
        });
        ClusterBuildSizes {
            acceleration_structure_size: s.acceleration_structure_size,
            build_scratch_size: s.build_scratch_size,
        }
    }
}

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

#[cfg(test)]
fn upload_bytes(d: &Arc<VulkanDevice>, name: &str, bytes: &[u8]) -> Result<GpuBuffer> {
    let mut b = GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        bytes.len() as u64,
        BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    b.write_mapped(0, bytes)?;
    Ok(b)
}

#[cfg(test)]
pub(super) fn upload<T: bytemuck::Pod>(
    d: &Arc<VulkanDevice>,
    name: &str,
    items: &[T],
) -> Result<GpuBuffer> {
    upload_bytes(d, name, bytemuck::cast_slice(items))
}

/// Upload Vulkan ABI structs whose `Default` zeroes all padding bytes.
#[cfg(test)]
pub(super) unsafe fn upload_vk_structs<T: Copy>(
    d: &Arc<VulkanDevice>,
    name: &str,
    items: &[T],
) -> Result<GpuBuffer> {
    let bytes = unsafe {
        std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items))
    };
    upload_bytes(d, name, bytes)
}
