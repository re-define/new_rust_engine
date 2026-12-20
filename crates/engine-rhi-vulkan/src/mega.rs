//! VK_NV_cluster_acceleration_structure revision 4. ash 0.38 predates the NV
//! commands. Only this module mirrors the additional Vulkan ABI.

mod abi;
mod build;
mod shared;
#[cfg(test)]
mod tests;
mod tlas;

pub(crate) use abi::Features;
pub use abi::MegaDevice;
pub use build::{AccelerationBuild, BuildResources, ClusterRange, GeometryInput, ResidentClusters};
pub use shared::{SharedClusterInstances, SharedClusterTemplate, SharedScratchPool};
pub use tlas::{RayInstance, RayTopLevel};
