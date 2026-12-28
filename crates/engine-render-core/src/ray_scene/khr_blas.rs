//! Vendor-agnostic standard Vulkan KHR triangle BLAS pool and persistent TLAS.
//!
//! When `VK_NV_cluster_acceleration_structure` is unavailable (AMD RDNA2/3/4, Intel Arc,
//! RTX 20/30), `KhrBlasPool` caches per-`AssetId` standard KHR triangle BLASes
//! (`PREFER_FAST_TRACE` static + `ALLOW_UPDATE` dynamic skinned refit) and shares the exact
//! same persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact + cross-slot
//! `ALLOW_UPDATE` TLAS refit) and `NaniteAssemblyAsset` part expansion as the NV CLAS path.

use super::surfaces::{Attribute, Blas, Header, Surface};
use super::{RayInput, RayScene, is_valid_affine};
use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot, snapshot::pack_unorm8x4,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId, EntityId};
use engine_rhi::{BufferHandle, BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, KhrBlasInput, MAX_FRAMES_IN_FLIGHT, MemoryClass,
    MemoryLocation, VulkanDevice,
    mega::{AccelerationBuild, BuildResources, RayTopLevel},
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
    static_blas_map: HashMap<AssetId, Blas>,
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

impl RayScene {
    /// Standard Vulkan KHR triangle BLAS + TLAS path for GPUs without
    /// `VK_NV_cluster_acceleration_structure` (AMD RDNA2/3/4, Intel Arc, RTX 20/30).
    /// Shares the persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact +
    /// cross-slot `ALLOW_UPDATE` TLAS refit), `NaniteAssemblyAsset` part expansion,
    /// and dynamic skinned KHR BLAS refit.
    pub(super) fn prepare_standard_khr(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 4096 {
            self.touch_l1.resize(4096, (0, AssetId::INVALID));
        }
        self.static_emit_cache.ensure_sized();

        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();

        let origin = input.scene_origin;
        let geom = input.geom_streaming;
        let asset_dag_id = input.asset_dag_id;
        let matrices = &snapshot.scene.skin_matrices;
        let uploaded = matrices.len().min(crate::GpuSceneCache::MAX_SKIN_MATRICES);
        let previous_model = |item: crate::RenderItem| {
            if item.motion_valid() {
                item.previous_model_at(origin)
            } else {
                item.model_at(origin)
            }
        };
        let previous_base = |item: crate::RenderItem| {
            let skin = item.skin();
            if item.motion_valid() && skin.previous.saturating_add(skin.count) as usize <= uploaded
            {
                skin.previous
            } else {
                skin.offset
            }
        };

        let mut blas_builds = Vec::new();
        let mut skinned_scratch = Vec::new();
        let mut asm_cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)> = Vec::new();

        self.persistent.begin_frame(origin);

        // Order dynamic instances nearest-to-camera first (prioritizing skinned characters) so
        // near-camera actors never lose shadows or reflections under extreme crowd counts.
        let cam_in_origin = (snapshot.camera.world_pos - origin).as_vec3();
        let mut ordered_items: Vec<_> = snapshot.scene.instances().collect();
        ordered_items.sort_unstable_by(|a, b| {
            let a_char = a.skin().count > 0 && !a.geometry().wind;
            let b_char = b.skin().count > 0 && !b.geometry().wind;
            let da = (a.model_at(origin).w_axis.truncate() - cam_in_origin).length_squared();
            let db = (b.model_at(origin).w_axis.truncate() - cam_in_origin).length_squared();
            b_char.cmp(&a_char).then_with(|| da.total_cmp(&db))
        });

        for item in ordered_items {
            let model = item.model_at(origin);

            let asm_id = item.geometry().assembly;
            if asm_id.is_valid() {
                let assembly =
                    if let Some((_, cached)) = asm_cache.iter().find(|(cid, _)| *cid == asm_id) {
                        cached.clone()
                    } else {
                        let fetched = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id));
                        if asm_cache.len() < 64 {
                            asm_cache.push((asm_id, fetched.clone()));
                        }
                        fetched
                    };
                let Some(assembly) = assembly else {
                    continue;
                };
                let has_skin = item.skin().count > 0;
                let is_dynamic = item.dynamic() || has_skin;
                let prev_m = if is_dynamic {
                    previous_model(item)
                } else {
                    model
                };
                let model_ok = !has_skin && is_valid_affine(model);
                let tint = item.surface().tint;
                let casts = item.geometry().cast_shadow;
                let prev_b = if has_skin { previous_base(item) } else { 0 };
                for p in &assembly.placements {
                    let Some(part) = assembly.parts.get(p.part_index as usize) else {
                        continue;
                    };
                    let id = part.mesh.id;
                    if !id.is_valid() {
                        continue;
                    }
                    let (part_model, part_prev) =
                        if !has_skin && p.local_transform == Mat4::IDENTITY {
                            if !model_ok {
                                continue;
                            }
                            (model, prev_m)
                        } else {
                            let bone = |base: u32| {
                                if p.bone_index >= item.skin().count {
                                    return Mat4::IDENTITY;
                                }
                                matrices
                                    .get(base.saturating_add(p.bone_index) as usize)
                                    .copied()
                                    .unwrap_or(Mat4::IDENTITY)
                            };
                            let m = model * bone(item.skin().offset) * p.local_transform;
                            if !is_valid_affine(m) {
                                continue;
                            }
                            let pm = if is_dynamic {
                                prev_m * bone(prev_b) * p.local_transform
                            } else {
                                m
                            };
                            (m, pm)
                        };
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    self.touched.insert(id, self.epoch);
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        part.material.id,
                        input.materials,
                    );
                    let Some(blas) = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (asset_dag_id.get(&id).copied(), geom),
                        !mat.cutout,
                        &mut blas_builds,
                    )?
                    else {
                        continue;
                    };
                    let surface = Surface {
                        material: mat,
                        tint: pack_unorm8x4(std::array::from_fn(|i| tint[i] * p.tint[i])),
                        casts,
                    };
                    if is_dynamic {
                        self.persistent
                            .emit_dynamic_animated(part_model, part_prev, blas, surface);
                    } else {
                        self.persistent.emit_dynamic(part_model, blas, surface);
                    }
                }
                continue;
            }

            let id = item.geometry().mesh.id;
            if !id.is_valid() || !is_valid_affine(model) {
                continue;
            }
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                continue;
            };
            self.touched.insert(id, self.epoch);
            let mat = (input.materials)(item.surface().material);
            let surface = Surface {
                material: mat,
                tint: pack_unorm8x4(item.surface().tint),
                casts: item.geometry().cast_shadow,
            };

            let skin = item.skin();
            let is_skinned = skin.count > 0
                && !item.geometry().wind
                && (skin.offset as usize).saturating_add(skin.count as usize) <= uploaded
                && !mesh.joints.is_empty()
                && mesh.joints.len() == mesh.positions.len()
                && mesh.weights.len() == mesh.positions.len();

            let blas = if is_skinned {
                let start = skin.offset as usize;
                let palette = &matrices[start..start + skin.count as usize];
                skin_mesh_positions(&mesh, palette, &mut skinned_scratch);
                let Some(b) = self.khr_pool.ensure_or_refit_dynamic(
                    d,
                    (id, item.entity()),
                    self.epoch,
                    &skinned_scratch,
                    &mesh,
                    !mat.cutout,
                    &mut blas_builds,
                    input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
                    input.deletions,
                )?
                else {
                    continue;
                };
                b
            } else {
                let Some(b) = self.khr_pool.ensure_static_or_ndag(
                    d,
                    id,
                    Some(&mesh),
                    (asset_dag_id.get(&id).copied(), geom),
                    !mat.cutout,
                    &mut blas_builds,
                )?
                else {
                    continue;
                };
                b
            };

            if item.dynamic() || is_skinned {
                self.persistent.emit_dynamic_animated(
                    model,
                    previous_model(item),
                    blas,
                    surface,
                );
            } else {
                self.persistent.emit_dynamic(model, blas, surface);
            }
        }

        // Ensure static KHR BLASes exist for all active static/FastGeo/HLOD pages (deduplicated via L1).
        let blocks = &snapshot.scene.static_frame;
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            let id = page.mesh;
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.khr_pool.static_blas_map.contains_key(&id) {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        page.material,
                        input.materials,
                    );
                    let _ = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (asset_dag_id.get(&id).copied(), geom),
                        !mat.cutout,
                        &mut blas_builds,
                    )?;
                }
            }
        }

        self.khr_pool.prune_stale_dynamic(
            self.epoch,
            input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
            input.deletions,
        );

        let empty_wind = HashMap::new();
        let (static_topology_changed, _) = self.persistent.sync_static_pages(
            blocks,
            &self.khr_pool.static_blas_map,
            &empty_wind,
            None,
            input.materials,
            input.surface_edits,
            prep_epoch,
            &mut self.static_emit_cache,
        )?;

        let had_builds = !blas_builds.is_empty();
        for build in blas_builds {
            rdg.add_system(
                "RaySceneBuildKhrBLAS",
                RdgQueue::AsyncCompute,
                vec![],
                vec![],
                GpuCommand::acceleration(build),
                true,
            );
        }

        let retire_tl = input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
        self.dyn_stats = self.persistent.dyn_stats();
        let cam_in_origin = (snapshot.camera.world_pos - input.scene_origin).as_vec3();
        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            input.update_pipes,
            static_topology_changed,
            None,
            None,
            cam_in_origin,
        )?;
        self.bindings = prepared_gpu.bindings_bda;
        self.fixed_opaque = prepared_gpu.fixed_opaque;
        self.cutouts = if prepared_gpu.needs_coverage {
            prepared_gpu.bindings_bda
        } else {
            0
        };
        self.reads.push(prepared_gpu.bindings_handle);
        self.reads.extend(self.khr_pool.handles());
        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
            self.khr_pool.declare(frame, site)?;
        }
        if had_builds {
            self.khr_pool.retire_static_scratches(retire_tl, input.deletions);
        }

        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
            retire_tl,
            input.deletions,
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        rdg.add_system(
            "RaySceneBuildKhrTLAS",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(compact_id, RdgBufferUsage::AccelerationInput)],
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(frame_slot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::RayTracingBackend;

    #[test]
    fn cpu_skin_mesh_positions_matches_blended_palette() {
        let mesh = MeshAsset {
            bake_surface: None,
            name: "skinned_tri".into(),
            positions: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            joints: vec![[0, 1, 0, 0], [1, 0, 0, 0], [0, 0, 0, 0]],
            weights: vec![[0.5, 0.5, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.0; 4]],
            indices: vec![0, 1, 2],
            bounds_center: [0.0; 3],
            bounds_radius: 2.0,
            flags: engine_assets::MeshFlags::NONE,
        };
        let palette = [
            Mat4::from_translation(Vec3::new(0.0, 4.0, 0.0)),
            Mat4::from_translation(Vec3::new(0.0, 10.0, 0.0)),
        ];
        let mut out = Vec::new();
        skin_mesh_positions(&mesh, &palette, &mut out);
        assert_eq!(out.len(), 3);
        assert!((Vec3::from_array(out[0]) - Vec3::new(1.0, 7.0, 0.0)).length() < 1e-5);
        assert!((Vec3::from_array(out[1]) - Vec3::new(0.0, 12.0, 0.0)).length() < 1e-5);
        assert_eq!(out[2], [0.0, 0.0, 0.0]);
    }

    #[test]
    fn khr_blas_pool_caches_static_and_refits_dynamic_on_gpu() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        if !device.ray_tracing_capabilities().supports_standard_khr() {
            return Ok(());
        }
        let mesh = MeshAsset {
            bake_surface: None,
            name: "test_tri".into(),
            positions: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            joints: Vec::new(),
            weights: Vec::new(),
            indices: vec![0, 1, 2],
            bounds_center: [0.5, 0.5, 0.0],
            bounds_radius: 1.5,
            flags: engine_assets::MeshFlags::NONE,
        };
        let id = AssetId::from_path("test_khr_tri");
        let mut pool = KhrBlasPool::default();
        let mut builds = Vec::new();
        let first = pool
            .ensure_static(&device, id, &mesh, true, &mut builds)?
            .expect("built static KHR BLAS");
        assert_eq!(builds.len(), 1);
        assert_eq!(pool.static_count(), 1);
        assert_eq!(pool.static_blas_map.get(&id).unwrap().address, first.address);

        // Cache hit emits zero additional builds.
        let second = pool
            .ensure_static(&device, id, &mesh, true, &mut builds)?
            .expect("cached static KHR BLAS");
        assert_eq!(first.address, second.address);
        assert_eq!(builds.len(), 1);

        // Dynamic BLAS builds once with surface_data then refits in place preserving both addresses.
        let deletions = DeferredDeletionQueue::default();
        let ent = EntityId::new(0, 1);
        let dyn0 = pool
            .ensure_or_refit_dynamic(
                &device,
                (id, ent),
                1,
                &mesh.positions,
                &mesh,
                true,
                &mut builds,
                0,
                &deletions,
            )?
            .expect("built dynamic KHR BLAS");
        assert_eq!(builds.len(), 2);
        assert_ne!(dyn0.data, 0);
        let shifted = [[0.0, 1.0, 0.0], [2.0, 1.0, 0.0], [0.0, 3.0, 0.0]];
        let dyn1 = pool
            .ensure_or_refit_dynamic(
                &device,
                (id, ent),
                2,
                &shifted,
                &mesh,
                true,
                &mut builds,
                0,
                &deletions,
            )?
            .expect("refit dynamic KHR BLAS");
        assert_eq!(dyn0.address, dyn1.address);
        assert_eq!(dyn0.data, dyn1.data);
        assert_eq!(builds.len(), 3);
        Ok(())
    }
}
