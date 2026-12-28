//! Vendor-agnostic standard Vulkan KHR triangle BLAS pool and persistent TLAS.
//!
//! When `VK_NV_cluster_acceleration_structure` is unavailable (AMD RDNA2/3/4, Intel Arc,
//! RTX 20/30), `KhrBlasPool` caches per-`AssetId` standard KHR triangle BLASes
//! (`PREFER_FAST_TRACE` static + `ALLOW_UPDATE` dynamic skinned refit) and shares the exact
//! same persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact + cross-slot
//! `ALLOW_UPDATE` TLAS refit) and `NaniteAssemblyAsset` part expansion as the NV CLAS path.

mod frame;
#[cfg(test)]
mod tests;

use super::surfaces::{Attribute, Blas, Header};
use anyhow::Result;
use engine_assets::MeshAsset;
use engine_core::{AssetId, EntityId};
use engine_rhi::{BufferHandle, BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, KhrBlasInput, MemoryClass, MemoryLocation,
    VulkanDevice, mega::AccelerationBuild,
};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

struct KhrBlasEntry {
    blas: KhrBlas,
    /// Surface attribute header + per-vertex `[Attribute]` matching `RayGeometry` layout.
    surface_data: GpuBuffer,
}

fn build_khr_surface_data_slices(
    d: &Arc<VulkanDevice>,
    blas: &KhrBlas,
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    vertex_count: usize,
) -> Result<GpuBuffer> {
    let mut attrs = Vec::with_capacity(vertex_count);
    for i in 0..vertex_count {
        let normal = engine_assets::pack_oct_normal_snorm16x2(
            normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
        );
        let uv = uvs.get(i).copied().unwrap_or_default();
        attrs.push(Attribute::new(normal, uv));
    }
    let attrs_bytes = bytemuck::cast_slice(&attrs);
    let mut surface_data = GpuBuffer::new(
        Arc::clone(d),
        MemoryClass::RayTracing,
        "KhrBlasSurfaceData",
        (std::mem::size_of::<Header>() + attrs_bytes.len()) as u64,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    let header = Header {
        indices: blas.index_address(),
        positions: blas.vertex_address(),
        topology: surface_data.device_address + std::mem::size_of::<Header>() as u64,
        clusters: 0,
        vertices: blas.vertex_count,
    };
    surface_data.write_mapped(0, bytemuck::bytes_of(&header))?;
    surface_data.write_mapped(std::mem::size_of::<Header>(), attrs_bytes)?;
    Ok(surface_data)
}

fn build_khr_surface_data(
    d: &Arc<VulkanDevice>,
    blas: &KhrBlas,
    mesh: &MeshAsset,
) -> Result<GpuBuffer> {
    build_khr_surface_data_slices(d, blas, &mesh.normals, &mesh.uvs, mesh.positions.len())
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
    for ((&pos, &j), &w) in mesh
        .positions
        .iter()
        .zip(&mesh.joints)
        .zip(&mesh.weights)
    {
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
    /// Keyed by `(AssetId, EntityId)` (including entity generation) with last-touched `epoch` for pruning.
    dynamic_entries: HashMap<(AssetId, EntityId), (KhrBlasEntry, u64)>,
}

impl KhrBlasPool {
    #[inline]
    pub(crate) fn has_static(&self, id: AssetId) -> bool {
        self.static_entries.contains_key(&id)
    }

    /// Ensure a static `PREFER_FAST_TRACE` standard KHR BLAS exists for `id`, falling back to
    /// `.ndag` `RootPage` triangles unpacked from `geom` when cold CPU `MeshAsset` buffers were released!
    pub(super) fn ensure_static_or_ndag(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        mesh: Option<&MeshAsset>,
        dag: (Option<u32>, &mut crate::geometry_streaming::GeometryStreamingSystem),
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
            return self.ensure_static(d, id, m, opaque, builds);
        }
        let (Some(aid), geom) = dag else {
            return Ok(None);
        };
        let Some(unpacked) = geom.take_khr_root_triangles(aid) else {
            return Ok(None);
        };
        if unpacked.positions.is_empty() || unpacked.indices.len() < 3 {
            return Ok(None);
        }
        let tri_indices = &unpacked.indices[..(unpacked.indices.len() / 3) * 3];
        let (blas, build_cmd) = KhrBlas::build(
            d,
            &KhrBlasInput {
                positions: &unpacked.positions,
                indices: tri_indices,
                opaque,
                allow_update: false,
            },
        )?;
        let surface_data = build_khr_surface_data_slices(
            d,
            &blas,
            &unpacked.normals,
            &unpacked.uvs,
            unpacked.positions.len(),
        )?;
        let handle = Blas {
            address: blas.address,
            data: surface_data.device_address,
        };
        builds.push(build_cmd);
        self.static_entries
            .insert(id, KhrBlasEntry { blas, surface_data });
        self.static_blas_map.insert(id, handle);
        Ok(Some(handle))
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
        if mesh.positions.is_empty() || mesh.indices.len() < 3 {
            return Ok(None);
        }
        let tri_indices = &mesh.indices[..(mesh.indices.len() / 3) * 3];
        let (blas, build_cmd) = KhrBlas::build(
            d,
            &KhrBlasInput {
                positions: &mesh.positions,
                indices: tri_indices,
                opaque,
                allow_update: false,
            },
        )?;
        let surface_data = build_khr_surface_data(d, &blas, mesh)?;
        let handle = Blas {
            address: blas.address,
            data: surface_data.device_address,
        };
        builds.push(build_cmd);
        self.static_entries
            .insert(id, KhrBlasEntry { blas, surface_data });
        self.static_blas_map.insert(id, handle);
        Ok(Some(handle))
    }

    /// Build or in-place refit a dynamic `ALLOW_UPDATE` KHR BLAS for skinned/deforming geometry.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_or_refit_dynamic(
        &mut self,
        d: &Arc<VulkanDevice>,
        key: (AssetId, EntityId),
        epoch: u64,
        positions: &[[f32; 3]],
        mesh: &MeshAsset,
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) -> Result<Option<Blas>> {
        if positions.is_empty() || mesh.indices.len() < 3 {
            return Ok(None);
        }
        if let Some((existing, last_epoch)) = self.dynamic_entries.get_mut(&key)
            && existing.blas.vertex_count as usize == positions.len()
            && existing.blas.triangle_count as usize == mesh.indices.len() / 3
        {
            *last_epoch = epoch;
            let cmd = existing.blas.refit(d, positions)?;
            builds.push(cmd);
            return Ok(Some(Blas {
                address: existing.blas.address,
                data: existing.surface_data.device_address,
            }));
        }
        let tri_indices = &mesh.indices[..(mesh.indices.len() / 3) * 3];
        let (blas, cmd) = KhrBlas::build(
            d,
            &KhrBlasInput {
                positions,
                indices: tri_indices,
                opaque,
                allow_update: true,
            },
        )?;
        let surface_data = build_khr_surface_data(d, &blas, mesh)?;
        let handle = Blas {
            address: blas.address,
            data: surface_data.device_address,
        };
        builds.push(cmd);
        if let Some((old, _)) = self
            .dynamic_entries
            .insert(key, (KhrBlasEntry { blas, surface_data }, epoch))
        {
            deferred.push(retire_tl, old);
        }
        Ok(Some(handle))
    }

    /// Reclaim dynamic skinned BLASes whose entities were despawned or streamed out.
    pub(super) fn prune_stale_dynamic(
        &mut self,
        current_epoch: u64,
        retire_tl: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        for (_, (entry, _)) in self
            .dynamic_entries
            .extract_if(|_, (_, last_epoch)| current_epoch.saturating_sub(*last_epoch) > 8)
        {
            deferred.push(retire_tl, entry);
        }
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
        for (_, (entry, _)) in self.dynamic_entries.extract_if(|&(id, _), _| dirty(id)) {
            deferred.push(retire, entry);
        }
    }

    pub fn handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.static_entries
            .values()
            .chain(self.dynamic_entries.values().map(|(e, _)| e))
            .flat_map(|e| {
                [
                    e.surface_data.handle,
                    e.blas.vertex_buffer_handle(),
                    e.blas.index_buffer_handle(),
                ]
            })
    }

    pub fn declare(&self, frame: &mut dyn ResourceAuditFrame, site: ResourceSiteDesc) -> Result<()> {
        for entry in self
            .static_entries
            .values()
            .chain(self.dynamic_entries.values().map(|(e, _)| e))
        {
            frame.audit_buffer(entry.surface_data.handle, site, false)?;
            entry.blas.declare(frame, site)?;
        }
        Ok(())
    }

    pub fn static_count(&self) -> usize {
        self.static_entries.len()
    }
}
