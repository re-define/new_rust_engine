//! Asset-shared NV cluster templates, multi-pose CLAS+BLAS instantiations, and scratch pool.

use super::abi::{Bottom, Instantiate, Limits, Template, storage, upload};
use super::build::{AccelerationBuild, Build, BuildResources, ClusterRange, NvBuild};
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Context, Result, ensure};
use bytemuck::Zeroable;
use std::sync::Arc;

/// Growable per-slot `GpuOnly` scratch buffer shared across sequential cluster AS builds.
#[derive(Default)]
pub struct SharedScratchPool {
    buffer: Option<GpuBuffer>,
    capacity: u64,
}

impl SharedScratchPool {
    /// Ensure at least `bytes` of scratch capacity, retiring any replaced buffer into `retire`.
    pub fn ensure(
        &mut self,
        d: &Arc<VulkanDevice>,
        bytes: u64,
        retire: &mut BuildResources,
    ) -> Result<u64> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let needed = bytes.max(ext.scratch_alignment);
        if self.buffer.is_none() || self.capacity < needed {
            let alloc_bytes = needed.next_power_of_two().max(1 << 20);
            let next = storage(
                d,
                alloc_bytes,
                "SharedClusterScratch",
                ext.scratch_alignment,
            )?;
            if let Some(old) = self.buffer.replace(next) {
                retire.keep_buffer(old);
            }
            self.capacity = alloc_bytes;
        }
        Ok(self
            .buffer
            .as_ref()
            .unwrap()
            .device_address
            .next_multiple_of(ext.scratch_alignment))
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        if let Some(buf) = &self.buffer {
            frame.buffer(buf.handle, site, true)?;
        }
        Ok(())
    }
}

/// Asset-level NV cluster templates compiled once per `AssetId` (`op = 3`) and shared
/// across all deformed poses and flight slots.
pub struct SharedClusterTemplate {
    templates: GpuBuffer,
    pub indices: GpuBuffer,
    ranges: Vec<ClusterRange>,
    template_base: u64,
    template_stride: u64,
    instance_stride: u64,
    blas_bytes: u64,
    max_tri: u32,
    max_vert: u32,
    total_tri: u32,
    total_vert: u32,
    pub vertex_count: u32,
    pub cluster_count: u32,
}

/// Per-slot multi-pose CLAS+BLAS allocation instantiated from one `SharedClusterTemplate`.
pub struct SharedClusterInstances {
    storage: GpuBuffer,
    control: GpuBuffer,
    pub bottom_addresses: Vec<u64>,
    pub scratch_bytes: u64,
    cluster_count: u32,
    max_tri: u32,
    max_vert: u32,
    per_pose_tri: u32,
    per_pose_vert: u32,
    capacity: u32,
    inst_src: u64,
    inst_dst: u64,
    blas_src: u64,
    blas_dst: u64,
}

impl SharedClusterTemplate {
    /// Compile a single asset's NV cluster templates once from pre-validated `ClusterTemplate` data.
    pub fn compile(
        d: &Arc<VulkanDevice>,
        slot_resources: &mut BuildResources,
        scratch_pool: &mut SharedScratchPool,
        ranges: &[ClusterRange],
        positions: &[[f32; 3]],
        indices_bytes: &[u8],
    ) -> Result<(Self, AccelerationBuild)> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let count = u32::try_from(ranges.len())?;
        ensure!(count > 0, "empty shared cluster template");
        let max_v = ext.max_vertices.min(256);
        let max_t = ext.max_triangles.min(511);
        let mut limits = Limits {
            op: 3,
            count,
            max_tri: 0,
            max_vert: 0,
            total_tri: 0,
            total_vert: 0,
        };
        for r in ranges {
            ensure!(
                (1..=max_v).contains(&r.vertices) && (1..=max_t).contains(&r.triangles),
                "invalid cluster size"
            );
            debug_assert!(
                (r.first_index as usize + r.triangles as usize * 3) <= indices_bytes.len()
                    && (r.first_vertex as usize + r.vertices as usize) <= positions.len()
            );
            limits.max_tri = limits.max_tri.max(r.triangles);
            limits.max_vert = limits.max_vert.max(r.vertices);
            limits.total_tri = limits
                .total_tri
                .checked_add(r.triangles)
                .context("too many triangles")?;
            limits.total_vert = limits
                .total_vert
                .checked_add(r.vertices)
                .context("too many vertices")?;
        }
        let a = ext.alignment;
        let inst_limits = Limits { op: 4, ..limits };
        let blas_limits = Limits {
            op: 1,
            count: 1,
            max_tri: count,
            total_tri: count,
            max_vert: 0,
            total_vert: 0,
        };
        let template_stride = limits
            .single()
            .sizes(d)
            .acceleration_structure_size
            .next_multiple_of(a);
        let instance_stride = inst_limits
            .single()
            .sizes(d)
            .acceleration_structure_size
            .next_multiple_of(a);
        let blas_bytes = blas_limits
            .single()
            .sizes(d)
            .acceleration_structure_size
            .next_multiple_of(a);
        ensure!(
            template_stride > 0 && instance_stride > 0 && blas_bytes > 0,
            "driver returned empty shared cluster sizes"
        );
        let scratch_bytes = limits.sizes(d).build_scratch_size;
        let scratch = scratch_pool.ensure(d, scratch_bytes, slot_resources)?;

        let templates = storage(
            d,
            template_stride * u64::from(count),
            "SharedAssetClusterTemplates",
            a,
        )?;
        let template_base = templates.device_address.next_multiple_of(a);
        let indices = upload(d, "SharedAssetTemplateIndices", indices_bytes)?;
        let bind_positions = slot_resources.keep(upload(d, "SharedAssetBindPositions", positions)?);

        let mut dst = Vec::with_capacity(ranges.len());
        let mut src = Vec::with_capacity(ranges.len());
        for (id, r) in ranges.iter().enumerate() {
            let template_addr = template_base + template_stride * id as u64;
            dst.push(template_addr);
            src.push(Template {
                id: id as u32,
                counts: r.triangles | (r.vertices << 9) | (1 << 24) | (1 << 28),
                geometry: 4 << 29,
                index_stride: 1,
                vertex_stride: 12,
                indices: indices.device_address + u64::from(r.first_index),
                vertices: bind_positions + u64::from(r.first_vertex) * 12,
                ..Template::zeroed()
            });
        }
        let dst_buf = slot_resources.keep(upload(d, "SharedAssetTemplateDst", &dst)?);
        let compile_cmd = slot_resources.command(d, limits, &src, dst_buf, scratch)?;

        Ok((
            Self {
                templates,
                indices,
                ranges: ranges.to_vec(),
                template_base,
                template_stride,
                instance_stride,
                blas_bytes,
                max_tri: limits.max_tri,
                max_vert: limits.max_vert,
                total_tri: limits.total_tri,
                total_vert: limits.total_vert,
                vertex_count: u32::try_from(positions.len())?,
                cluster_count: count,
            },
            compile_cmd,
        ))
    }

    /// Instantiate `capacity` pose BLASes from this already-compiled NV template into one
    /// `GpuOnly` CLAS+BLAS buffer and one packed `CpuToGpu` control buffer (zero `op=3` compile).
    pub fn instantiate(
        &self,
        d: &Arc<VulkanDevice>,
        capacity: usize,
        positions_base: u64,
        pose_stride_bytes: u64,
    ) -> Result<SharedClusterInstances> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        ensure!(capacity > 0, "empty shared cluster instantiation");
        let a = ext.alignment;
        let cap_u32 = u32::try_from(capacity)?;
        let total_clusters = self
            .cluster_count
            .checked_mul(cap_u32)
            .context("cluster count overflow")?;

        let inst_limits = Limits {
            op: 4,
            count: total_clusters,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            total_tri: self
                .total_tri
                .checked_mul(cap_u32)
                .context("triangle count overflow")?,
            total_vert: self
                .total_vert
                .checked_mul(cap_u32)
                .context("vertex count overflow")?,
        };
        let blas_limits = Limits {
            op: 1,
            count: cap_u32,
            max_tri: self.cluster_count,
            total_tri: total_clusters,
            max_vert: 0,
            total_vert: 0,
        };
        let scratch_bytes = inst_limits
            .sizes(d)
            .build_scratch_size
            .max(blas_limits.sizes(d).build_scratch_size);

        let clas_region_bytes = self.instance_stride * u64::from(total_clusters);
        let blas_region_bytes = self.blas_bytes * u64::from(cap_u32);
        let storage_buf = storage(
            d,
            clas_region_bytes + blas_region_bytes,
            "SharedPoseClusterGeometry",
            a,
        )?;
        let base = storage_buf.device_address.next_multiple_of(a);

        let mut bottom_addresses = Vec::with_capacity(capacity);
        for pose in 0..capacity {
            bottom_addresses.push(base + clas_region_bytes + self.blas_bytes * pose as u64);
        }

        // Pack [clas_dst_addrs | blas_dst_addrs | Instantiate[total_clusters] | Bottom[capacity]]
        // into one single CpuToGpu buffer to minimize Vulkan allocation count.
        let addr_count = total_clusters as usize + capacity;
        let addrs_bytes = addr_count * size_of::<u64>();
        let inst_offset = (addrs_bytes as u64).next_multiple_of(16) as usize;
        let inst_bytes = total_clusters as usize * size_of::<Instantiate>();
        let blas_offset = ((inst_offset + inst_bytes) as u64).next_multiple_of(16) as usize;
        let blas_bytes_ctrl = capacity * size_of::<Bottom>();
        let total_ctrl = blas_offset + blas_bytes_ctrl;

        let mut control = GpuBuffer::new(
            d.clone(),
            MemoryClass::RayTracing,
            "SharedPoseClusterControl",
            total_ctrl as u64,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::INDIRECT_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;

        let mut addrs = Vec::with_capacity(addr_count);
        addrs.extend((0..u64::from(total_clusters)).map(|i| base + i * self.instance_stride));
        addrs.extend_from_slice(&bottom_addresses);

        let mut insts = Vec::with_capacity(total_clusters as usize);
        for pose in 0..capacity {
            let pose_verts = positions_base + pose as u64 * pose_stride_bytes;
            for (c, r) in self.ranges.iter().enumerate() {
                insts.push(Instantiate {
                    id: 0,
                    geometry: 0,
                    template: self.template_base + self.template_stride * c as u64,
                    vertices: pose_verts + u64::from(r.first_vertex) * 12,
                    stride: 12,
                });
            }
        }

        let ctrl_base = control.device_address;
        let inst_dst = ctrl_base;
        let blas_dst = ctrl_base + u64::from(total_clusters) * 8;
        let mut blases = Vec::with_capacity(capacity);
        for pose in 0..capacity {
            blases.push(Bottom {
                count: self.cluster_count,
                stride: 8,
                clusters: inst_dst + u64::from(self.cluster_count) * pose as u64 * 8,
            });
        }

        control.write_mapped(0, bytemuck::cast_slice(&addrs))?;
        control.write_mapped(inst_offset, bytemuck::cast_slice(&insts))?;
        control.write_mapped(blas_offset, bytemuck::cast_slice(&blases))?;

        Ok(SharedClusterInstances {
            storage: storage_buf,
            control,
            bottom_addresses,
            scratch_bytes,
            cluster_count: self.cluster_count,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            per_pose_tri: self.total_tri,
            per_pose_vert: self.total_vert,
            capacity: cap_u32,
            inst_src: ctrl_base + inst_offset as u64,
            inst_dst,
            blas_src: ctrl_base + blas_offset as u64,
            blas_dst,
        })
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
        written: bool,
    ) -> Result<()> {
        frame.buffer(self.templates.handle, site, written)?;
        frame.buffer(self.indices.handle, site, false)
    }
}

impl SharedClusterInstances {
    /// Produce `[instantiate_clas, build_blas]` commands for `active_poses` (`1..=capacity`)
    /// bound to the current slot scratch address.
    pub fn commands(&self, scratch: u64, active_poses: u32) -> [AccelerationBuild; 2] {
        let count_poses = active_poses.clamp(1, self.capacity);
        let active_clusters = self.cluster_count * count_poses;
        let inst_limits = Limits {
            op: 4,
            count: active_clusters,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            total_tri: self.per_pose_tri * count_poses,
            total_vert: self.per_pose_vert * count_poses,
        };
        let blas_limits = Limits {
            op: 1,
            count: count_poses,
            max_tri: self.cluster_count,
            total_tri: active_clusters,
            max_vert: 0,
            total_vert: 0,
        };
        [
            AccelerationBuild(Build::Clusters(NvBuild {
                limits: inst_limits,
                src: self.inst_src,
                stride: size_of::<Instantiate>() as u64,
                dst: self.inst_dst,
                scratch,
            })),
            AccelerationBuild(Build::Clusters(NvBuild {
                limits: blas_limits,
                src: self.blas_src,
                stride: size_of::<Bottom>() as u64,
                dst: self.blas_dst,
                scratch,
            })),
        ]
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        frame.buffer(self.storage.handle, site, true)?;
        frame.buffer(self.control.handle, site, true)
    }
}
