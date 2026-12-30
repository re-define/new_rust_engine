//! Acceleration structure build commands and frame-slot temporary build resources.

use super::abi::{ClusterBuildLimits, ClusterOpMode};
use super::ptlas::PtlasBuild;
use super::tlas::{RayInstance, instance_geometry, top_info_with_mode};
use crate::{GpuBuffer, VulkanDevice};
use anyhow::Result;
use ash::vk;

/// Full GPU-indirect `VK_NV_cluster_acceleration_structure` build/move command supporting
/// `IMPLICIT_DESTINATIONS`, `EXPLICIT_DESTINATIONS`, `MOVE_OBJECTS`,
/// `BUILD_TRIANGLE_CLUSTER`, `BUILD_TRIANGLE_CLUSTER_TEMPLATE`, `INSTANTIATE_TRIANGLE_CLUSTER`,
/// `BUILD_CLUSTERS_BOTTOM_LEVEL`, and GPU-driven `count_address`.
#[derive(Clone)]
pub struct NvIndirectBuild {
    pub limits: ClusterBuildLimits,
    pub implicit: u64,
    pub implicit_bytes: u64,
    pub scratch: u64,
    pub scratch_bytes: u64,
    pub dst_addresses: u64,
    pub dst_addresses_stride: u64,
    pub dst_addresses_bytes: u64,
    pub dst_sizes: u64,
    pub dst_sizes_stride: u64,
    pub dst_sizes_bytes: u64,
    pub src_infos: u64,
    pub src_infos_stride: u64,
    pub src_infos_bytes: u64,
    pub count_address: u64,
    pub resolution_flags: u32,
}

#[derive(Clone)]
pub(super) struct TopBuild {
    pub(super) instances: u64,
    pub(super) count: u32,
    pub(super) src: vk::AccelerationStructureKHR,
    pub(super) dst: vk::AccelerationStructureKHR,
    pub(super) scratch: u64,
    pub(super) update: bool,
}

#[derive(Clone)]
pub struct AccelerationBuild(pub(super) Build);

impl engine_rhi::AccelerationKernel for AccelerationBuild {
    #[inline]
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[derive(Clone)]
pub(super) enum Build {
    ClustersIndirect(NvIndirectBuild),
    KhrBlas(crate::ray_tracing::KhrBlasBuild),
    Scene(TopBuild),
    Ptlas(PtlasBuild),
}

impl AccelerationBuild {
    pub(crate) fn khr_blas(build: crate::ray_tracing::KhrBlasBuild) -> Self {
        Self(Build::KhrBlas(build))
    }

    pub fn clusters_indirect(build: NvIndirectBuild) -> Self {
        Self(Build::ClustersIndirect(build))
    }

    pub(crate) fn validate(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        match &self.0 {
            Build::ClustersIndirect(b) => {
                if b.implicit != 0 {
                    frame.device_address(b.implicit, b.implicit_bytes.max(1), site, true)?;
                }
                if b.scratch != 0 {
                    frame.device_address(b.scratch, b.scratch_bytes.max(1), site, true)?;
                }
                if b.dst_addresses != 0 {
                    let written = b.limits.mode == ClusterOpMode::ImplicitDestinations;
                    frame.device_address(
                        b.dst_addresses,
                        b.dst_addresses_bytes.max(1),
                        site,
                        written,
                    )?;
                }
                if b.dst_sizes != 0 {
                    frame.device_address(b.dst_sizes, b.dst_sizes_bytes.max(1), site, true)?;
                }
                if b.src_infos != 0 {
                    frame.device_address(b.src_infos, b.src_infos_bytes.max(1), site, false)?;
                }
                if b.count_address != 0 {
                    frame.device_address(b.count_address, 4, site, false)?;
                }
                Ok(())
            }
            Build::KhrBlas(b) => b.validate(frame, site),
            Build::Scene(b) => {
                frame.device_address(
                    b.instances,
                    u64::from(b.count.max(1)) * size_of::<RayInstance>() as u64,
                    site,
                    false,
                )?;
                if b.update && b.src != vk::AccelerationStructureKHR::null() {
                    frame.acceleration(b.src, site)?;
                }
                frame.acceleration(b.dst, site)?;
                frame.device_address(b.scratch, 1, site, true)
            }
            Build::Ptlas(b) => b.validate(frame, site),
        }
    }

    pub(crate) fn record(&self, d: &VulkanDevice, cmd: vk::CommandBuffer) {
        let explicit_region = |addr, stride, size| vk::StridedDeviceAddressRegionKHR {
            device_address: addr,
            stride,
            size,
        };
        match &self.0 {
            Build::ClustersIndirect(b) => {
                let ext = d.mega.as_ref().expect("enabled cluster acceleration");
                b.limits.with_input(|input| {
                    let info = vk::ClusterAccelerationStructureCommandsInfoNV::default()
                        .input(input)
                        .dst_implicit_data(b.implicit)
                        .scratch_data(b.scratch)
                        .dst_addresses_array(explicit_region(
                            b.dst_addresses,
                            b.dst_addresses_stride,
                            b.dst_addresses_bytes,
                        ))
                        .dst_sizes_array(explicit_region(
                            b.dst_sizes,
                            b.dst_sizes_stride,
                            b.dst_sizes_bytes,
                        ))
                        .src_infos_array(explicit_region(
                            b.src_infos,
                            b.src_infos_stride,
                            b.src_infos_bytes,
                        ))
                        .src_infos_count(b.count_address)
                        .address_resolution_flags(
                            vk::ClusterAccelerationStructureAddressResolutionFlagsNV::from_raw(
                                b.resolution_flags,
                            ),
                        );
                    unsafe {
                        ext.ext
                            .cmd_build_cluster_acceleration_structure_indirect(cmd, &info);
                    }
                });
            }
            Build::KhrBlas(b) => b.record(d, cmd),
            Build::Scene(b) => {
                let khr = d.rt_khr.as_ref().expect("enabled KHR ray tracing");
                let geometry = [instance_geometry(b.instances)];
                let mode = if b.update {
                    vk::BuildAccelerationStructureModeKHR::UPDATE
                } else {
                    vk::BuildAccelerationStructureModeKHR::BUILD
                };
                let mut info = top_info_with_mode(&geometry, mode)
                    .dst_acceleration_structure(b.dst)
                    .scratch_data(vk::DeviceOrHostAddressKHR {
                        device_address: b.scratch,
                    });
                if b.update {
                    info = info.src_acceleration_structure(b.src);
                }
                let range =
                    vk::AccelerationStructureBuildRangeInfoKHR::default().primitive_count(b.count);
                unsafe {
                    khr.accel
                        .cmd_build_acceleration_structures(cmd, &[info], &[Some(&[range])])
                };
            }
            Build::Ptlas(b) => b.record(d, cmd),
        }
        // Serialize scratch reuse and expose build outputs. Only the destination
        // includes compute work, so SHADER_WRITE belongs to that scope alone.
        let stage = vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR;
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(stage)
            .src_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                    | vk::AccessFlags2::TRANSFER_WRITE,
            )
            .dst_stage_mask(stage | vk::PipelineStageFlags2::COMPUTE_SHADER)
            .dst_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR
                    | vk::AccessFlags2::SHADER_READ
                    | vk::AccessFlags2::SHADER_WRITE,
            )];
        unsafe {
            d.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&barrier),
            )
        };
    }
}

/// Temporary host inputs and retired tables kept alive until the active frame slot completes.
#[derive(Default)]
pub struct BuildResources(Vec<GpuBuffer>);

impl BuildResources {
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        for buffer in &self.0 {
            frame.audit_buffer(buffer.handle, site, false)?;
        }
        Ok(())
    }

    pub fn keep_buffer(&mut self, b: GpuBuffer) {
        self.0.push(b);
    }

    #[cfg(test)]
    pub(super) fn keep(&mut self, b: GpuBuffer) -> u64 {
        let address = b.device_address;
        self.0.push(b);
        address
    }
}
