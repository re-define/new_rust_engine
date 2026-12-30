//! Vendor-agnostic standard Vulkan KHR triangle BLAS pool and persistent TLAS.
//!
//! When `VK_NV_cluster_acceleration_structure` is unavailable (AMD RDNA2/3/4, Intel Arc,
//! RTX 20/30), `KhrBlasPool` caches per-`AssetId` standard KHR triangle BLASes
//! (`PREFER_FAST_TRACE` static + `ALLOW_UPDATE` dynamic skinned refit) and shares the exact
//! same persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact + cross-slot
//! `ALLOW_UPDATE` TLAS refit) and `NaniteAssemblyAsset` part expansion as the NV CLAS path.

mod draws;
mod dynamic;
mod frame;
#[cfg(test)]
mod tests;

use super::surfaces::{Attribute, Blas, Header};
use anyhow::Result;
use engine_assets::MeshAsset;
use engine_core::AssetId;
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, MemoryClass, MemoryLocation, VulkanDevice,
    mega::AccelerationBuild,
};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

struct KhrBlasEntry {
    blas: KhrBlas,
    /// Static entries store attributes inline. Dynamic headers point to their mesh's shared table.
    surface_data: GpuBuffer,
}

impl KhrBlasEntry {
    fn binding(&self) -> Blas {
        Blas {
            address: self.blas.address,
            data: self.surface_data.device_address,
        }
    }

    fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        frame.audit_buffer(self.surface_data.handle, site, false)?;
        self.blas.declare(frame, site)
    }
}

fn surface_attributes(
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    vertex_count: usize,
) -> Vec<Attribute> {
    let mut attrs = Vec::with_capacity(vertex_count);
    for i in 0..vertex_count {
        let normal = engine_assets::pack_oct_normal_snorm16x2(
            normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
        );
        let uv = uvs.get(i).copied().unwrap_or_default();
        attrs.push(Attribute::new(normal, uv));
    }
    attrs
}

fn surface_header(blas: &KhrBlas, topology: u64) -> Header {
    Header {
        indices: blas.index_address(),
        positions: blas.vertex_address(),
        topology,
        clusters: 0,
        vertices: blas.vertex_count(),
    }
}

fn build_khr_surface_data_slices(
    d: &Arc<VulkanDevice>,
    blas: &KhrBlas,
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    vertex_count: usize,
) -> Result<GpuBuffer> {
    let attrs = surface_attributes(normals, uvs, vertex_count);
    let attrs_bytes = bytemuck::cast_slice(&attrs);
    let mut surface_data = GpuBuffer::new(
        Arc::clone(d),
        MemoryClass::RayTracing,
        "KhrBlasSurfaceData",
        (std::mem::size_of::<Header>() + attrs_bytes.len()) as u64,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    let header = surface_header(
        blas,
        surface_data.device_address + size_of::<Header>() as u64,
    );
    surface_data.write_mapped(0, bytemuck::bytes_of(&header))?;
    surface_data.write_mapped(std::mem::size_of::<Header>(), attrs_bytes)?;
    Ok(surface_data)
}

/// Evaluate CPU linear-blend skinning matching GPU `shaders/core/skinning.slang` for KHR dynamic BLAS refit.
pub(super) fn skin_mesh_positions(mesh: &MeshAsset, palette: &[Mat4], out: &mut Vec<[f32; 3]>) {
    out.clear();
    out.reserve(mesh.positions.len());
    if palette.is_empty()
        || mesh.joints.len() != mesh.positions.len()
        || mesh.weights.len() != mesh.positions.len()
    {
        out.extend_from_slice(&mesh.positions);
        return;
    }
    let last = palette.len() - 1;
    for ((&pos, &j), &w) in mesh.positions.iter().zip(&mesh.joints).zip(&mesh.weights) {
        let sum = w[0] + w[1] + w[2] + w[3];
        if sum <= 1e-4 {
            out.push(pos);
            continue;
        }
        let inv = 1.0 / sum;
        let p = Vec3::from_array(pos);
        let mut acc = Vec3::ZERO;
        for lane in 0..4 {
            let wl = w[lane] * inv;
            if wl > 0.0 {
                let m = palette[(j[lane] as usize).min(last)];
                acc += m.transform_point3(p) * wl;
            }
        }
        out.push(if acc.is_finite() { acc.to_array() } else { pos });
    }
}

/// Per-`AssetId` standard KHR triangle BLAS cache (vendor-agnostic AMD / Intel / NVIDIA).
#[derive(Default)]
pub struct KhrBlasPool {
    static_entries: HashMap<AssetId, KhrBlasEntry>,
    /// Flat mirror of `static_entries` (`AssetId -> Blas`) fed directly into `PersistentRayPool`.
    pub(super) static_blas_map: HashMap<AssetId, Blas>,
    poses: dynamic::PosePool,
}

struct StaticMeshSlices<'a> {
    positions: &'a [[f32; 3]],
    indices: &'a [u32],
    normals: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
}

impl KhrBlasPool {
    #[inline]
    pub(crate) fn has_static(&self, id: AssetId) -> bool {
        self.static_entries.contains_key(&id)
    }

    fn build_and_insert_static(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        slices: StaticMeshSlices<'_>,
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Option<Blas>> {
        if slices.positions.is_empty() || slices.indices.len() < 3 {
            return Ok(None);
        }
        let tri_indices = &slices.indices[..(slices.indices.len() / 3) * 3];
        let (blas, build_cmd) = KhrBlas::build_static(d, slices.positions, tri_indices, opaque)?;
        let surface_data = build_khr_surface_data_slices(
            d,
            &blas,
            slices.normals,
            slices.uvs,
            slices.positions.len(),
        )?;
        let entry = KhrBlasEntry { blas, surface_data };
        let handle = entry.binding();
        builds.push(build_cmd);
        self.static_entries.insert(id, entry);
        self.static_blas_map.insert(id, handle);
        Ok(Some(handle))
    }

    /// Ensure a static `PREFER_FAST_TRACE` standard KHR BLAS exists for `id`, falling back to
    /// `.ndag` `RootPage` triangles unpacked from `geom` when cold CPU `MeshAsset` buffers were released!
    pub(super) fn ensure_static_or_ndag(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        mesh: Option<&MeshAsset>,
        dag: (
            Option<u32>,
            &mut crate::geometry_streaming::GeometryStreamingSystem,
        ),
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Option<Blas>> {
        if let Some(&handle) = self.static_blas_map.get(&id) {
            return Ok(Some(handle));
        }
        if let Some(m) = mesh
            && !m.positions.is_empty()
            && m.indices.len() >= 3
        {
            return self.build_and_insert_static(
                d,
                id,
                StaticMeshSlices {
                    positions: &m.positions,
                    indices: &m.indices,
                    normals: &m.normals,
                    uvs: &m.uvs,
                },
                opaque,
                builds,
            );
        }
        let (Some(aid), geom) = dag else {
            return Ok(None);
        };
        let Some(unpacked) = geom.take_khr_root_triangles(aid) else {
            return Ok(None);
        };
        self.build_and_insert_static(
            d,
            id,
            StaticMeshSlices {
                positions: &unpacked.positions,
                indices: &unpacked.indices,
                normals: &unpacked.normals,
                uvs: &unpacked.uvs,
            },
            opaque,
            builds,
        )
    }

    /// Ensure a static `PREFER_FAST_TRACE` standard KHR BLAS exists for `(id, mesh)`.
    /// Any newly built BLAS appends its `AccelerationBuild` command to `builds`.
    pub(super) fn ensure_static(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        mesh: &MeshAsset,
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Option<Blas>> {
        if let Some(&handle) = self.static_blas_map.get(&id) {
            return Ok(Some(handle));
        }
        self.build_and_insert_static(
            d,
            id,
            StaticMeshSlices {
                positions: &mesh.positions,
                indices: &mesh.indices,
                normals: &mesh.normals,
                uvs: &mesh.uvs,
            },
            opaque,
            builds,
        )
    }

    /// Release one-shot build scratch buffers for static (`!allow_update`) KHR BLASes after
    /// their initial build command has been scheduled in the current frame.
    pub(super) fn retire_static_scratches(
        &mut self,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        for entry in self.static_entries.values_mut() {
            if let Some(scratch) = entry.blas.take_static_scratch() {
                deferred.push(retire_tl, scratch);
            }
        }
    }

    pub fn retire(
        &mut self,
        dirty: impl Fn(AssetId) -> bool,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        self.static_blas_map.retain(|&id, _| !dirty(id));
        for (_, entry) in self.static_entries.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, entry);
        }
        self.poses.retire(dirty, retire, deferred);
    }

    /// Host-written surface, vertex and index buffers have no GPU producer. Audit their
    /// lifetime once per frame. Any future GPU writes must also declare RDG dependencies.
    pub fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        for entry in self.static_entries.values() {
            entry.declare(frame, site)?;
        }
        self.poses.declare(frame, site)
    }

    pub fn static_count(&self) -> usize {
        self.static_entries.len()
    }
}
