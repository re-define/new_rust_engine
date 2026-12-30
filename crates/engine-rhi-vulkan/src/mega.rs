//! `VK_NV_cluster_acceleration_structure` & `VK_NV_partitioned_acceleration_structure` wrappers
//! backed directly by `ash::nv::cluster_acceleration_structure` and
//! `ash::nv::partitioned_acceleration_structure`.

mod abi;
mod build;
mod ptlas;
#[cfg(test)]
mod tests;
mod tlas;

pub(crate) use abi::probe_cluster_acceleration;
pub use abi::{
    CLUSTER_TEMPLATE_INFO_BYTES, CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, ClusterBuildLimits,
    ClusterBuildSizes, ClusterOp, ClusterOpMode, ClusterType, INSTANTIATE_CLUSTER_INFO_BYTES,
    MOVE_OBJECTS_INFO_BYTES, MegaDevice, TRIANGLE_CLUSTER_INFO_BYTES,
};
pub use build::{AccelerationBuild, BuildResources, NvIndirectBuild};
pub(crate) use ptlas::probe_partitioned_acceleration;
pub use ptlas::{
    PTLAS_INDIRECT_COMMAND_BYTES, PTLAS_PARTITION_GLOBAL, PTLAS_WRITE_INSTANCE_BYTES,
    PtlasBuildInput, PtlasConfig, PtlasDevice, PtlasTopLevel,
};
pub use tlas::{RayInstance, RayTopLevel, TlasRefitHandle};
