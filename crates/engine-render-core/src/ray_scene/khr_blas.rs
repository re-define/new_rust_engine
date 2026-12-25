//! Vendor-agnostic standard Vulkan KHR triangle BLAS pool and dual Near/Far-Field TLAS.
//!
//! When `VK_NV_cluster_acceleration_structure` is unavailable (AMD RDNA2/3/4, Intel Arc,
//! RTX 20/30), `KhrBlasPool` caches per-`AssetId` standard KHR triangle BLASes
//! (`PREFER_FAST_TRACE` static + `ALLOW_UPDATE` dynamic skinned refit) and shares the exact
//! same persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact + cross-slot
//! `ALLOW_UPDATE` TLAS refit) and `NaniteAssemblyAsset` part expansion as the NV CLAS path.
//! `FarFieldTlas` manages distant HLOD/proxy aggregate instances beyond `[180, 220] m`.

use super::surfaces::{Attribute, Blas, Header, Surface};
use super::{RayInput, RayScene, is_valid_affine, transform};
use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot, snapshot::pack_unorm8x4,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferHandle, BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, KhrBlasInput, MAX_FRAMES_IN_FLIGHT, MemoryClass,
    MemoryLocation, VulkanDevice,
    mega::{AccelerationBuild, BuildResources, RayInstance, RayTopLevel},
};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

/// Configuration for dual Near/Far-Field TLAS handoff (UE 5.10 Lumen Far Field equivalent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FarFieldTlasConfig {
    /// Enable separate far-field HLOD/proxy TLAS beyond the near ray-tracing radius.
    pub enabled: bool,
    /// Distance (meters) where near TLAS begins dithering into the far-field TLAS.
    pub handoff_start_m: f32,
    /// Distance (meters) where rays transition 100% to the far-field TLAS.
    pub handoff_end_m: f32,
    /// Maximum far-field ray-tracing extent (meters).
    pub max_far_distance_m: f32,
}

impl Default for FarFieldTlasConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            handoff_start_m: 180.0,
            handoff_end_m: 220.0,
            max_far_distance_m: 2_000.0,
        }
    }
}

impl FarFieldTlasConfig {
    /// Smooth `[0.0, 1.0]` blend factor across `[handoff_start_m, handoff_end_m]` for
    /// near-to-far TLAS dither handoff.
    #[inline]
    pub fn handoff_weight(self, distance_m: f32) -> f32 {
        if !self.enabled || distance_m <= self.handoff_start_m {
            return 0.0;
        }
        let span = (self.handoff_end_m - self.handoff_start_m).max(1e-3);
        let t = ((distance_m - self.handoff_start_m) / span).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// True if an instance centered at `distance_m` with `radius_m` overlaps the far-field range.
    #[inline]
    pub fn includes_far(self, distance_m: f32, radius_m: f32) -> bool {
        self.enabled
            && distance_m + radius_m >= self.handoff_start_m
            && distance_m - radius_m <= self.max_far_distance_m
    }
}

struct KhrBlasEntry {
    blas: KhrBlas,
    /// Surface attribute header + per-vertex `[Attribute]` matching `RayGeometry` layout.
    surface_data: GpuBuffer,
}

fn build_khr_surface_data(
    d: &Arc<VulkanDevice>,
    blas: &KhrBlas,
    mesh: &MeshAsset,
) -> Result<GpuBuffer> {
    let mut attrs = Vec::with_capacity(mesh.positions.len());
    for i in 0..mesh.positions.len() {
        let normal = engine_assets::pack_oct_normal_snorm16x2(
            mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
        );
        let uv = mesh.uvs.get(i).copied().unwrap_or_default();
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
        dynamic_normals: 0,
        topology: surface_data.device_address + std::mem::size_of::<Header>() as u64,
        clusters: 0,
        vertices: blas.vertex_count,
        _pad: [0; 2],
    };
    surface_data.write_mapped(0, bytemuck::bytes_of(&header))?;
    surface_data.write_mapped(std::mem::size_of::<Header>(), attrs_bytes)?;
    Ok(surface_data)
}

/// Evaluate CPU linear-blend skinning matching GPU `shaders/skinning.slang` for KHR dynamic BLAS refit.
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
    dynamic_entries: HashMap<(AssetId, u32), KhrBlasEntry>,
}

impl KhrBlasPool {
    #[inline]
    pub(crate) fn has_static(&self, id: AssetId) -> bool {
        self.static_entries.contains_key(&id)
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
    pub(super) fn ensure_or_refit_dynamic(
        &mut self,
        d: &Arc<VulkanDevice>,
        key: (AssetId, u32),
        positions: &[[f32; 3]],
        mesh: &MeshAsset,
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Option<Blas>> {
        if positions.is_empty() || mesh.indices.len() < 3 {
            return Ok(None);
        }
        if let Some(existing) = self.dynamic_entries.get_mut(&key)
            && existing.blas.vertex_count as usize == positions.len()
            && existing.blas.triangle_count as usize == mesh.indices.len() / 3
        {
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
        self.dynamic_entries
            .insert(key, KhrBlasEntry { blas, surface_data });
        Ok(Some(handle))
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
        for (_, entry) in self.dynamic_entries.extract_if(|&(id, _), _| dirty(id)) {
            deferred.push(retire, entry);
        }
    }

    pub fn handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.static_entries
            .values()
            .chain(self.dynamic_entries.values())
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
            .chain(self.dynamic_entries.values())
        {
            frame.audit_buffer(entry.surface_data.handle, site, false)?;
            entry.blas.declare(frame, site)?;
        }
        Ok(())
    }

    pub fn static_count(&self) -> usize {
        self.static_entries.len()
    }

    pub fn dynamic_count(&self) -> usize {
        self.dynamic_entries.len()
    }
}

/// Secondary Far-Field TLAS storing HLOD / distant aggregate instances beyond `handoff_start_m`.
#[derive(Default)]
pub struct FarFieldTlas {
    slots: [Option<RayTopLevel>; MAX_FRAMES_IN_FLIGHT],
    active_address: u64,
    active_instances: u32,
}

impl FarFieldTlas {
    #[inline]
    pub fn address(&self) -> u64 {
        self.active_address
    }

    #[inline]
    pub fn instance_count(&self) -> u32 {
        self.active_instances
    }

    pub fn reset(&mut self) {
        self.active_address = 0;
        self.active_instances = 0;
    }

    /// Prepare and record the far-field TLAS build into the RDG when far instances are present.
    pub fn prepare(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        instances: &[RayInstance],
    ) -> Result<()> {
        if instances.is_empty() {
            self.reset();
            return Ok(());
        }
        let slot = &mut self.slots[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let build = RayTopLevel::prepare(d, slot, instances)?;
        rdg.add_image_system(
            "RaySceneBuildFarFieldTLAS",
            vec![],
            GpuCommand::acceleration(build),
            true,
        );
        self.active_address = slot.as_ref().map_or(0, |s| s.address);
        self.active_instances = instances.len() as u32;
        Ok(())
    }
}

impl RayScene {
    /// Standard Vulkan KHR triangle BLAS + TLAS path for GPUs without
    /// `VK_NV_cluster_acceleration_structure` (AMD RDNA2/3/4, Intel Arc, RTX 20/30).
    /// Shares the persistent `GpuOnly` `PersistentRayPool` (GPU clear/patch/compact +
    /// cross-slot `ALLOW_UPDATE` TLAS refit), `NaniteAssemblyAsset` part expansion,
    /// dynamic skinned KHR BLAS refit, and dual Near/Far-Field TLAS handoff.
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
        let cam_world_pos = snapshot.camera.world_pos;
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
        let mut far_instances = Vec::new();
        let mut skinned_scratch = Vec::new();
        let mut asm_cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)> = Vec::new();

        self.persistent.begin_frame(origin);

        for item in snapshot.scene.instances() {
            let model = item.model_at(origin);
            let dist = item.model_at(cam_world_pos).w_axis.truncate().length();
            let in_far = self
                .far_field_config
                .includes_far(dist, item.bounds().radius);
            let in_near =
                dist <= self.far_field_config.handoff_end_m || !self.far_field_config.enabled;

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
                    let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                        continue;
                    };
                    self.touched.insert(id, self.epoch);
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        part.material.id,
                        input.materials,
                    );
                    let Some(blas) = self.khr_pool.ensure_static(
                        d,
                        id,
                        &mesh,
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
                    if in_far {
                        let mask = 2 | u32::from(casts);
                        far_instances.push(RayInstance {
                            transform: transform(part_model),
                            id_and_mask: (far_instances.len() as u32) | (mask << 24),
                            flags: 0,
                            blas: blas.address,
                        });
                    }
                    if in_near {
                        if is_dynamic {
                            self.persistent
                                .emit_dynamic_animated(part_model, part_prev, blas, surface);
                        } else {
                            self.persistent.emit_dynamic(part_model, blas, surface);
                        }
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
                && mesh.joints.len() == mesh.positions.len()
                && mesh.weights.len() == mesh.positions.len();

            let blas = if is_skinned {
                let start = skin.offset as usize;
                let palette = &matrices[start..start + skin.count as usize];
                skin_mesh_positions(&mesh, palette, &mut skinned_scratch);
                let Some(b) = self.khr_pool.ensure_or_refit_dynamic(
                    d,
                    (id, item.entity().index),
                    &skinned_scratch,
                    &mesh,
                    !mat.cutout,
                    &mut blas_builds,
                )?
                else {
                    continue;
                };
                b
            } else {
                let Some(b) =
                    self.khr_pool
                        .ensure_static(d, id, &mesh, !mat.cutout, &mut blas_builds)?
                else {
                    continue;
                };
                b
            };

            if in_far {
                let mask = 2 | u32::from(surface.casts);
                far_instances.push(RayInstance {
                    transform: transform(model),
                    id_and_mask: (far_instances.len() as u32) | (mask << 24),
                    flags: 0,
                    blas: blas.address,
                });
            }
            if in_near {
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
        }

        // Ensure static KHR BLASes exist for all active static/FastGeo/HLOD pages (deduplicated via L1).
        let blocks = &snapshot.scene.static_frame;
        for page in blocks.all_ray_sources() {
            let id = page.mesh;
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.khr_pool.static_blas_map.contains_key(&id)
                    && let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id))
                {
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        page.material,
                        input.materials,
                    );
                    let _ = self.khr_pool.ensure_static(
                        d,
                        id,
                        &mesh,
                        !mat.cutout,
                        &mut blas_builds,
                    )?;
                }
            }
        }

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

        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            input.update_pipes,
            static_topology_changed,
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

        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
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
        self.far_field.prepare(d, rdg, frame_slot, &far_instances)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::RayTracingBackend;

    #[test]
    fn far_field_handoff_weight_ramps_smoothly_across_band() {
        let cfg = FarFieldTlasConfig::default();
        assert_eq!(cfg.handoff_weight(0.0), 0.0);
        assert_eq!(cfg.handoff_weight(180.0), 0.0);
        assert!((cfg.handoff_weight(200.0) - 0.5).abs() < 1e-6);
        assert_eq!(cfg.handoff_weight(220.0), 1.0);
        assert_eq!(cfg.handoff_weight(500.0), 1.0);
        assert!(!cfg.includes_far(50.0, 10.0));
        assert!(cfg.includes_far(175.0, 10.0));
        assert!(cfg.includes_far(450.0, 25.0));
        assert!(!cfg.includes_far(2500.0, 50.0));
    }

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
        let dyn0 = pool
            .ensure_or_refit_dynamic(&device, (id, 0), &mesh.positions, &mesh, true, &mut builds)?
            .expect("built dynamic KHR BLAS");
        assert_eq!(builds.len(), 2);
        assert_ne!(dyn0.data, 0);
        let shifted = [[0.0, 1.0, 0.0], [2.0, 1.0, 0.0], [0.0, 3.0, 0.0]];
        let dyn1 = pool
            .ensure_or_refit_dynamic(&device, (id, 0), &shifted, &mesh, true, &mut builds)?
            .expect("refit dynamic KHR BLAS");
        assert_eq!(dyn0.address, dyn1.address);
        assert_eq!(dyn0.data, dyn1.data);
        assert_eq!(builds.len(), 3);

        // Verify far-field TLAS prepare with KHR BLAS instance.
        let mut rdg = GpuSystemGraph::new();
        let mut far = FarFieldTlas::default();
        far.prepare(
            &device,
            &mut rdg,
            0,
            &[RayInstance {
                transform: [1., 0., 0., 300., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0x0300_0000,
                flags: 0,
                blas: first.address,
            }],
        )?;
        assert_ne!(far.address(), 0);
        assert_eq!(far.instance_count(), 1);
        Ok(())
    }
}
