//! Asset-shared NV cluster templates, multi-pose CLAS+BLAS instantiations, and scratch pool.

use super::abi::{
    Bottom, ClusterBuildLimits, ClusterOp, ClusterOpMode, Instantiate, Template, storage, upload,
};
use super::build::{AccelerationBuild, BuildResources, ClusterRange};
use crate::{GpuBuffer, VulkanDevice};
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
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        if let Some(buf) = &self.buffer {
            frame.audit_buffer(buf.handle, site, true)?;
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
    pub bottom_addresses: Vec<u64>,
    clas_dst_addrs: Vec<u64>,
    insts: Vec<Instantiate>,
    cluster_count: u32,
    max_tri: u32,
    max_vert: u32,
    per_pose_tri: u32,
    per_pose_vert: u32,
    capacity: u32,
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
        let mut limits = ClusterBuildLimits::triangle_clusters(
            ClusterOp::BuildTriangleClusterTemplate,
            ClusterOpMode::ExplicitDestinations,
            count,
            [0, 0],
            [0, 0],
            true,
        );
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
        // Ephemeral per-frame wind CLAS+BLAS use PREFER_FAST_BUILD consistently across
        // op=3/op=4/op=1, and size each asset's CLAS slot to the uniform 128-tri/vert batch ceiling.
        let batch_max_tri = limits.max_tri.max(128).min(max_t);
        let batch_max_vert = limits.max_vert.max(128).min(max_v);
        let inst_limits = ClusterBuildLimits {
            op: ClusterOp::InstantiateTriangleCluster,
            max_tri: batch_max_tri,
            max_vert: batch_max_vert,
            fast_build: true,
            ..limits
        };
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ExplicitDestinations,
            1,
            count,
            count,
            true,
        );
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
        let dst_buf = slot_resources.keep_writable(upload(d, "SharedAssetTemplateDst", &dst)?);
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

    /// Reserve `capacity` pose CLAS+BLAS slots in one `GpuOnly` storage buffer (zero `op=3` compile).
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
        let clas_dst_addrs: Vec<u64> = (0..u64::from(total_clusters))
            .map(|i| base + i * self.instance_stride)
            .collect();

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

        Ok(SharedClusterInstances {
            storage: storage_buf,
            bottom_addresses,
            clas_dst_addrs,
            insts,
            cluster_count: self.cluster_count,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            per_pose_tri: self.total_tri,
            per_pose_vert: self.total_vert,
            capacity: cap_u32,
        })
    }

    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
        written: bool,
    ) -> Result<()> {
        frame.audit_buffer(self.templates.handle, site, written)?;
        frame.audit_buffer(self.indices.handle, site, false)
    }
}

impl SharedClusterInstances {
    /// Merge multiple active wind assets into ONE batched `Instantiate` (`op=4`) command and
    /// ONE batched `Bottom` (`op=1`) command with `PREFER_FAST_BUILD`, reducing per-asset AS
    /// pipeline barriers from `2 * N` down to 2 total!
    pub fn batch_commands(
        d: &Arc<VulkanDevice>,
        slot_resources: &mut BuildResources,
        scratch_pool: &mut SharedScratchPool,
        items: &[(&Self, u32)],
    ) -> Result<[AccelerationBuild; 2]> {
        ensure!(!items.is_empty(), "empty batched cluster instantiation");
        let mut total_clusters = 0u32;
        let mut total_poses = 0u32;
        let mut max_tri = 0u32;
        let mut max_vert = 0u32;
        let mut total_tri = 0u32;
        let mut total_vert = 0u32;
        let mut max_clusters_per_blas = 0u32;
        for &(inst, active_poses) in items {
            let poses = active_poses.clamp(1, inst.capacity);
            let clusters = inst.cluster_count * poses;
            total_clusters = total_clusters
                .checked_add(clusters)
                .context("batched cluster count overflow")?;
            total_poses = total_poses
                .checked_add(poses)
                .context("batched pose count overflow")?;
            max_tri = max_tri.max(inst.max_tri);
            max_vert = max_vert.max(inst.max_vert);
            total_tri = total_tri
                .checked_add(inst.per_pose_tri * poses)
                .context("batched triangle count overflow")?;
            total_vert = total_vert
                .checked_add(inst.per_pose_vert * poses)
                .context("batched vertex count overflow")?;
            max_clusters_per_blas = max_clusters_per_blas.max(inst.cluster_count);
        }

        let mut merged_addrs = Vec::with_capacity((total_clusters + total_poses) as usize);
        let mut merged_insts = Vec::with_capacity(total_clusters as usize);
        for &(inst, active_poses) in items {
            let poses = active_poses.clamp(1, inst.capacity);
            let clusters = (inst.cluster_count * poses) as usize;
            merged_addrs.extend_from_slice(&inst.clas_dst_addrs[..clusters]);
            merged_insts.extend_from_slice(&inst.insts[..clusters]);
        }
        for &(inst, active_poses) in items {
            let poses = active_poses.clamp(1, inst.capacity) as usize;
            merged_addrs.extend_from_slice(&inst.bottom_addresses[..poses]);
        }

        let addrs_base =
            slot_resources.keep_writable(upload(d, "BatchedWindClusterAddrs", &merged_addrs)?);
        let inst_dst = addrs_base;
        let blas_dst = addrs_base + u64::from(total_clusters) * 8;

        let mut merged_blases = Vec::with_capacity(total_poses as usize);
        let mut cluster_cursor = 0u64;
        for &(inst, active_poses) in items {
            let poses = active_poses.clamp(1, inst.capacity);
            for _ in 0..poses {
                merged_blases.push(Bottom {
                    count: inst.cluster_count,
                    stride: 8,
                    clusters: inst_dst + cluster_cursor * 8,
                });
                cluster_cursor += u64::from(inst.cluster_count);
            }
        }

        let inst_limits = ClusterBuildLimits::triangle_clusters(
            ClusterOp::InstantiateTriangleCluster,
            ClusterOpMode::ExplicitDestinations,
            total_clusters,
            [max_tri, max_vert],
            [total_tri, total_vert],
            true,
        );
        let blas_limits = ClusterBuildLimits::bottom_level(
            ClusterOpMode::ExplicitDestinations,
            total_poses,
            max_clusters_per_blas,
            total_clusters,
            true,
        );
        let scratch_bytes = inst_limits
            .sizes(d)
            .build_scratch_size
            .max(blas_limits.sizes(d).build_scratch_size);
        let scratch = scratch_pool.ensure(d, scratch_bytes, slot_resources)?;

        Ok([
            slot_resources.command(d, inst_limits, &merged_insts, inst_dst, scratch)?,
            slot_resources.command(d, blas_limits, &merged_blases, blas_dst, scratch)?,
        ])
    }

    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.storage.handle, site, true)
    }
}
