//! `VK_NV_cluster_acceleration_structure` rev 4 & `VK_NV_partitioned_acceleration_structure` rev 1.
//! ash 0.38 predates both NV extensions; only this module mirrors the additional Vulkan ABI.

mod abi;
mod build;
mod ptlas;
mod shared;
#[cfg(test)]
mod tests;
mod tlas;

pub(crate) use abi::Features;
pub use abi::{
    Bottom, ClusterBuildLimits, ClusterBuildSizes, ClusterOp, ClusterOpMode, ClusterType,
    Instantiate, MegaDevice, MoveObjectsInfo, Template, TriangleClusterInfo,
};
pub use build::{
    AccelerationBuild, BuildResources, ClusterRange, GeometryInput, NvIndirectBuild,
    ResidentClusters,
};
pub(crate) use ptlas::PtlasFeatures;
pub use ptlas::{
    PTLAS_PARTITION_GLOBAL, PtlasConfig, PtlasDevice, PtlasIndirectCommand, PtlasOp,
    PtlasTopLevel, PtlasUpdateInstance, PtlasWriteInstance, PtlasWritePartitionTranslation,
    ptlas_instance_flags,
};
pub use shared::{SharedClusterInstances, SharedClusterTemplate, SharedScratchPool};
pub use tlas::{RayInstance, RayTopLevel};
