//! Acceleration structure build commands, cluster compilation, and resident cluster buffers.

use super::abi::{
    Bottom, ClusterBuildLimits, ClusterOp, ClusterOpMode, Commands, Instantiate, NV_BASE, Template,
    storage, upload,
};
use super::ptlas::PtlasBuild;
use super::tlas::{RayInstance, instance_geometry, top_info_with_mode};
use crate::{GpuBuffer, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct NvBuild {
    pub(super) limits: ClusterBuildLimits,
    pub(super) src: u64,
    pub(super) stride: u64,
    pub(super) dst: u64,
    pub(super) scratch: u64,
}

/// Full GPU-indirect `VK_NV_cluster_acceleration_structure` build/move/size command supporting
/// `IMPLICIT_DESTINATIONS`, `EXPLICIT_DESTINATIONS`, `COMPUTE_SIZES`, `MOVE_OBJECTS`,
/// `BUILD_TRIANGLE_CLUSTER`, and GPU-driven `count_address`.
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
    Clusters(NvBuild),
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
            Build::Clusters(b) => {
                let n = u64::from(b.limits.count);
                frame.device_address(b.src, b.stride * n, site, false)?;
                frame.device_address(b.dst, 8 * n, site, true)?;
                frame.device_address(b.scratch, 1, site, true)
            }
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
        let region = |addr, stride, count: u32| vk::StridedDeviceAddressRegionKHR {
            device_address: addr,
            stride,
            size: stride * u64::from(count),
        };
        let explicit_region = |addr, stride, size| vk::StridedDeviceAddressRegionKHR {
            device_address: addr,
            stride,
            size,
        };
        match &self.0 {
            Build::Clusters(b) => {
                let ext = d.mega.as_ref().expect("enabled cluster acceleration");
                b.limits.with_input(|input| {
                    let info = Commands {
                        ty: NV_BASE + 6,
                        next: std::ptr::null(),
                        input,
                        implicit: 0,
                        scratch: b.scratch,
                        destinations: region(b.dst, 8, b.limits.count),
                        sizes: region(0, 4, 0),
                        sources: region(b.src, b.stride, b.limits.count),
                        count_address: 0,
                        resolution: 0,
                    };
                    unsafe { (ext.record)(cmd, &info) };
                });
            }
            Build::ClustersIndirect(b) => {
                let ext = d.mega.as_ref().expect("enabled cluster acceleration");
                b.limits.with_input(|input| {
                    let info = Commands {
                        ty: NV_BASE + 6,
                        next: std::ptr::null(),
                        input,
                        implicit: b.implicit,
                        scratch: b.scratch,
                        destinations: explicit_region(
                            b.dst_addresses,
                            b.dst_addresses_stride,
                            b.dst_addresses_bytes,
                        ),
                        sizes: explicit_region(b.dst_sizes, b.dst_sizes_stride, b.dst_sizes_bytes),
                        sources: explicit_region(b.src_infos, b.src_infos_stride, b.src_infos_bytes),
                        count_address: b.count_address,
                        resolution: b.resolution_flags,
                    };
                    unsafe { (ext.record)(cmd, &info) };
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
                        .cmd_build_acceleration_structures(cmd, &[info], &[&[range]])
                };
            }
            Build::Ptlas(b) => b.record(d, cmd),
        }
        // Every stage consumes the previous stage's addresses, sizes, and compacted outputs.
        let stage = vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR;
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(stage)
            .src_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                    | vk::AccessFlags2::SHADER_WRITE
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

pub use engine_core::{ClusterRange, GeometryInput};

/// Retained for as long as any TLAS references these clusters.
pub struct ResidentClusters {
    storage: GpuBuffer,
    pub bottom_addresses: Vec<u64>,
    /// Original UINT8 template index stream, addressed by ClusterRange.
    pub indices: GpuBuffer,
    /// Deformed batches use their slot's position buffer instead.
    pub positions: Option<GpuBuffer>,
}
/// Temporary host inputs, NV templates and build scratch retire with the frame slot.
#[derive(Default)]
pub struct BuildResources(Vec<(GpuBuffer, bool)>);
impl ResidentClusters {
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.indices.handle, site, false)?;
        if let Some(p) = &self.positions {
            frame.audit_buffer(p.handle, site, false)?;
        }
        frame.audit_buffer(self.storage.handle, site, false)
    }
}
impl BuildResources {
    /// Addresses nested inside the NV build input records are opaque to RDG.
    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        for (buffer, written) in &self.0 {
            frame.audit_buffer(buffer.handle, site, *written)?;
        }
        Ok(())
    }
    pub fn keep_buffer(&mut self, b: GpuBuffer) {
        self.0.push((b, false));
    }
    pub(super) fn keep(&mut self, b: GpuBuffer) -> u64 {
        let address = b.device_address;
        self.0.push((b, false));
        address
    }
    pub fn keep_writable(&mut self, b: GpuBuffer) -> u64 {
        let address = b.device_address;
        self.0.push((b, true));
        address
    }
    pub(super) fn command<T: Pod>(
        &mut self,
        d: &Arc<VulkanDevice>,
        limits: ClusterBuildLimits,
        src: &[T],
        dst: u64,
        scratch: u64,
    ) -> Result<AccelerationBuild> {
        let src = self.keep(upload(d, "ClusterBuildInputs", src)?);
        Ok(AccelerationBuild(Build::Clusters(NvBuild {
            limits,
            src,
            stride: size_of::<T>() as u64,
            dst,
            scratch,
        })))
    }

    pub fn compile(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        self.compile_inner(d, data, animated, true)
    }

    /// Compile cluster acceleration structures from pre-validated `ClusterTemplate`
    /// data, skipping redundant hot-path byte-by-byte index verification.
    pub fn compile_trusted(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        self.compile_inner(d, data, animated, false)
    }

    fn compile_inner(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
        validate_indices: bool,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let count = u32::try_from(data.clusters.len())?;
        ensure!(
            count > 0
                && data.mesh_counts.iter().all(|&v| v > 0)
                && data.mesh_counts.iter().map(|&v| v as u64).sum::<u64>() == count as u64,
            "invalid cluster ranges"
        );
        let mut templates = ClusterBuildLimits::triangle_clusters(
            ClusterOp::BuildTriangleClusterTemplate,
            ClusterOpMode::ExplicitDestinations,
            count,
            [0, 0],
            [0, 0],
            false,
        );
        let max_v = ext.max_vertices.min(256);
        let max_t = ext.max_triangles.min(511);
        for r in &data.clusters {
            ensure!(
                (1..=max_v).contains(&r.vertices) && (1..=max_t).contains(&r.triangles),
                "invalid cluster size"
            );
            if validate_indices {
                let begin = r.first_index as usize;
                let indices = data
                    .indices
                    .get(begin..begin + r.triangles as usize * 3)
                    .context("invalid cluster indices")?;
                ensure!(
                    indices.iter().all(|&i| u32::from(i) < r.vertices)
                        && r.first_vertex as usize + r.vertices as usize <= data.positions.len(),
                    "invalid local vertex"
                );
            } else {
                debug_assert!(
                    (r.first_index as usize + r.triangles as usize * 3) <= data.indices.len()
                        && (r.first_vertex as usize + r.vertices as usize) <= data.positions.len()
                );
            }
            templates.max_tri = templates.max_tri.max(r.triangles);
            templates.max_vert = templates.max_vert.max(r.vertices);
            templates.total_tri = templates
                .total_tri
                .checked_add(r.triangles)
                .context("too many triangles")?;
            templates.total_vert = templates
                .total_vert
                .checked_add(r.vertices)
                .context("too many vertices")?;
        }
        let instances = ClusterBuildLimits {
            op: ClusterOp::InstantiateTriangleCluster,
            ..templates
        };
        let bottom = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ExplicitDestinations,
            data.mesh_counts.len() as u32,
            *data.mesh_counts.iter().max().unwrap(),
            count,
            false,
        );
        let a = ext.alignment;
        let template_stride = templates
            .single()
            .sizes(d)
            .acceleration_structure_size
            .next_multiple_of(a);
        let instance_stride = instances
            .single()
            .sizes(d)
            .acceleration_structure_size
            .next_multiple_of(a);
        ensure!(
            template_stride > 0 && instance_stride > 0,
            "driver returned empty cluster sizes"
        );
        let scratch_bytes = [templates, instances, bottom]
            .into_iter()
            .map(|limits| limits.sizes(d).build_scratch_size)
            .max()
            .unwrap();
        let scratch = self
            .keep(storage(
                d,
                scratch_bytes,
                "ClusterScratch",
                ext.scratch_alignment,
            )?)
            .next_multiple_of(ext.scratch_alignment);
        let mut offset = instance_stride * u64::from(count);
        let mut bottom_addresses = Vec::with_capacity(data.mesh_counts.len());
        for &size in &data.mesh_counts {
            bottom_addresses.push(offset);
            let bytes = ClusterBuildLimits {
                max_tri: size,
                ..bottom
            }
            .single()
            .sizes(d)
            .acceleration_structure_size;
            ensure!(bytes > 0, "empty cluster BLAS");
            offset += bytes.next_multiple_of(a);
        }
        let storage_buf = storage(d, offset, "ClusterGeometry", a)?;
        let base = storage_buf.device_address.next_multiple_of(a);
        for addr in &mut bottom_addresses {
            *addr += base;
        }
        let temp = self
            .keep(storage(
                d,
                template_stride * u64::from(count),
                "ClusterTemplates",
                a,
            )?)
            .next_multiple_of(a);
        let indices = upload(d, "TemplateIndices", &data.indices)?;
        let index = indices.device_address;
        let mut positions = None;
        let vertex = if let Some(buffer) = animated {
            ensure!(
                buffer.size >= std::mem::size_of_val(data.positions.as_slice()) as u64,
                "undersized animated CLAS buffer"
            );
            buffer.device_address
        } else {
            let p = upload(d, "ClusterVertices", &data.positions)?;
            let address = p.device_address;
            positions = Some(p);
            address
        };
        let mut dst = Vec::with_capacity(data.clusters.len() * 2 + data.mesh_counts.len());
        let mut src = Vec::with_capacity(data.clusters.len());
        let mut inst = Vec::with_capacity(data.clusters.len());
        for (id, r) in data.clusters.iter().enumerate() {
            let vertices = vertex + u64::from(r.first_vertex) * 12;
            let template = temp + template_stride * id as u64;
            dst.push(template);
            // 9-bit counts, full precision positions, UINT8 indices, opaque triangles.
            src.push(Template {
                id: id as u32,
                counts: r.triangles | (r.vertices << 9) | (1 << 24) | (1 << 28),
                geometry: 4 << 29,
                index_stride: 1,
                vertex_stride: 12,
                indices: index + u64::from(r.first_index),
                vertices,
                ..Template::zeroed()
            });
            inst.push(Instantiate {
                id: 0,
                geometry: 0,
                template,
                vertices,
                stride: 12,
            });
        }
        dst.extend((0..u64::from(count)).map(|i| base + i * instance_stride));
        dst.extend_from_slice(&bottom_addresses);
        let addresses = self.keep(upload(d, "ClusterAddresses", &dst)?);
        let refs = addresses + 8 * u64::from(count);
        let mut next = refs;
        let blases: Vec<_> = data
            .mesh_counts
            .iter()
            .map(|&count| {
                let info = Bottom {
                    count,
                    stride: 8,
                    clusters: next,
                };
                next += 8 * u64::from(count);
                info
            })
            .collect();
        let ops = [
            self.command(d, templates, &src, addresses, scratch)?,
            self.command(d, instances, &inst, refs, scratch)?,
            self.command(d, bottom, &blases, next, scratch)?,
        ];
        Ok((
            ResidentClusters {
                storage: storage_buf,
                bottom_addresses,
                positions,
                indices,
            },
            ops,
        ))
    }
}
