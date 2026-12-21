//! Mesh-local cluster geometry is shared by all placements. A camera-relative
//! TLAS is rebuilt into the retired frame slot; BLAS addresses remain stable.

mod khr_blas;
mod skinned;
mod static_emit;
mod surfaces;
#[cfg(test)]
mod tests;
mod wind;

pub use khr_blas::{FarFieldTlas, FarFieldTlasConfig, KhrBlasPool};

use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RenderSnapshot, cluster_templates::ClusterTemplate,
    snapshot::pack_unorm8x4,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MaterialKey, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferHandle, BufferUsage, GeometryInstanceFlags, PipelineHandle};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use skinned::{BindVertex, Pose, SkinPush, SkinnedBatch, instance_parts};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::Arc,
};
use surfaces::{Batch, Blas, Instances, Surface, append_attributes};

// Re-export `RdgQueue` for `wind.rs` (`use super::*;`).
use crate::RdgQueue;

#[derive(Default)]
struct Slot {
    top: Option<RayTopLevel>,
    bindings: Option<GpuBuffer>,
    skin: Option<SkinnedBatch>,
    wind: wind::Pool,
    wind_scratch: SharedScratchPool,
    resources: BuildResources,
}

#[derive(Default)]
pub struct RayScene {
    slots: [Slot; MAX_FRAMES_IN_FLIGHT],
    resident: Vec<(Vec<AssetId>, Batch)>,
    bottom: HashMap<AssetId, Blas>,
    /// In-memory `ClusterTemplate` cache preventing repeated disk reads or re-partitioning
    /// during dynamic wind/skin BLAS creation. Invalidated per-asset in `retire_meshes`.
    templates: HashMap<AssetId, Arc<ClusterTemplate>>,
    /// Per-`AssetId` read-only wind templates + NV templates shared across poses and flight slots.
    shared_wind: HashMap<AssetId, Arc<wind::SharedWindAsset>>,
    /// Vendor-agnostic standard KHR triangle BLAS cache used when NV CLAS is unavailable.
    khr_pool: khr_blas::KhrBlasPool,
    /// Secondary far-field TLAS for HLOD / proxy aggregates beyond `far_field_config.handoff_start_m`.
    far_field: khr_blas::FarFieldTlas,
    pub far_field_config: khr_blas::FarFieldTlasConfig,
    // Empty lists memoize meshes that require per-vertex skinning.
    articulated: HashMap<AssetId, Vec<(u32, Blas)>>,
    epoch: u64,
    touched: HashMap<AssetId, u64>,
    tlas: u64,
    demand: crate::config::RayDemand,
    pub bindings: u64,
    pub cutouts: u64,
    // From the actual TLAS rows, including non-casters. Shadow cutouts
    // alone cannot decide whether a surface query needs alpha testing.
    fixed_opaque: bool,
    reads: Vec<BufferHandle>,
    selected_wind: HashSet<(AssetId, u32)>,
    pub(crate) wind_stats: [u32; 4],
    /// Persistent high-water TLAS/binding scratch reused across frames (avoids OS page faults).
    instances: Instances,
    /// Per-`prepare` monotonic epoch for direct-mapped L1 touch/BLAS/material caches.
    prepare_epoch: u64,
    touch_l1: Vec<(u64, AssetId)>,
    static_emit_cache: static_emit::StaticEmitCache,
}

#[inline]
pub(super) fn is_valid_affine(m: Mat4) -> bool {
    m.is_finite() && m.determinant().abs() >= 1e-12
}

pub(super) fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
}

pub(super) fn cached_template(
    cache: &mut HashMap<AssetId, Arc<ClusterTemplate>>,
    id: AssetId,
    mesh: &MeshAsset,
    dir: Option<&Path>,
) -> Result<Arc<ClusterTemplate>> {
    if let Some(existing) = cache.get(&id) {
        return Ok(Arc::clone(existing));
    }
    let loaded = Arc::new(ClusterTemplate::load(mesh, dir)?);
    cache.insert(id, Arc::clone(&loaded));
    Ok(loaded)
}

// Multiple BLAS live in one immutable GPU allocation. Detach only the keys
// that disappeared. Retire the allocation after its last live key leaves.
fn detach<T>(
    bottom: &mut HashMap<AssetId, T>,
    keys: &mut Vec<AssetId>,
    dirty: impl Fn(AssetId) -> bool,
) -> bool {
    keys.retain(|&id| {
        if dirty(id) {
            bottom.remove(&id);
            false
        } else {
            true
        }
    });
    keys.is_empty()
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RayMaterial {
    pub slot: u32,
    pub cutout: bool,
    pub interpreted: bool,
}

pub(crate) struct RayInput<'a> {
    pub wind: crate::RayWind,
    pub dir: Option<&'a Path>,
    pub skin: (PipelineHandle, u64),
    pub materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
    pub workers: &'a engine_jobs::WorkerPool,
}

impl RayScene {
    pub fn primary(&self) -> u64 {
        if self.demand.primary { self.tlas } else { 0 }
    }
    pub fn local(&self) -> u64 {
        if self.demand.local { self.tlas } else { 0 }
    }
    pub fn fixed_opaque_surfaces(&self) -> bool {
        self.fixed_opaque
    }
    pub fn surface(&self) -> u64 {
        if self.demand.surface { self.tlas } else { 0 }
    }
    pub fn far_field_tlas(&self) -> u64 {
        self.far_field.address()
    }
    pub fn far_field_instance_count(&self) -> u32 {
        self.far_field.instance_count()
    }
    pub(crate) fn reset(&mut self, demand: crate::config::RayDemand) {
        self.demand = demand;
        self.reads.clear();
        self.wind_stats = [0; 4];
        if !demand.any() {
            self.selected_wind.clear();
        }
        self.bindings = 0;
        self.cutouts = 0;
        self.fixed_opaque = false;
        self.tlas = 0;
        self.far_field.reset();
    }
    /// Consumers that reconstruct a surface, unlike any-hit shadow queries,
    /// read the vertex and material data behind these device addresses.
    pub fn surface_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        buffers: &mut Vec<(crate::RdgBufferId, RdgBufferUsage)>,
    ) {
        for &b in &self.reads {
            buffers.push((rdg.track_buffer(b), RdgBufferUsage::ComputeStorageRead));
        }
    }

    pub(crate) fn retire_meshes(
        &mut self,
        all: bool,
        ids: &HashSet<AssetId>,
        idle_frames: u64,
        retire: u64,
        deferred: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let before = self.touched.len();
        self.touched.retain(|id, when| {
            !all && !ids.contains(id) && self.epoch.saturating_sub(*when) <= idle_frames
        });
        if before == self.touched.len() && !all && ids.is_empty() {
            return;
        }
        let dirty = |id| !self.touched.contains_key(&id);
        self.articulated.retain(|&id, _| !dirty(id));
        self.templates.retain(|&id, _| !dirty(id));
        self.khr_pool.retire(dirty, retire, deferred);
        for (_, shared) in self.shared_wind.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, shared);
        }
        for (_, resident) in self
            .resident
            .extract_if(.., |(meshes, _)| detach(&mut self.bottom, meshes, dirty))
        {
            deferred.push(retire, resident);
        }
        for slot in &mut self.slots {
            slot.wind.retire(dirty, retire, deferred);
            // Skin batches share vertex offsets and are rebuilt as a unit.
            if let Some(batch) = slot
                .skin
                .take_if(|batch| batch.meshes.iter().copied().any(dirty))
            {
                deferred.push(retire, batch);
            }
        }
    }

    pub(crate) fn prepare(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        use engine_rhi::RayTracingBackend;
        // Dispatch to vendor-agnostic standard KHR triangle BLAS path on AMD/Intel/non-CLAS GPUs.
        if !d.supports_cluster_acceleration()
            && d.supports_ray_queries()
            && d.supports_acceleration_structures()
        {
            return self.prepare_standard_khr(d, rdg, snapshot, assets, input);
        }
        let RayInput {
            dir,
            skin,
            materials,
            wind,
            workers,
        } = input;
        let use_wind = wind == crate::RayWind::Near;
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 1024 {
            self.touch_l1.resize(1024, (0, AssetId::INVALID));
        }
        let mut requests = wind::Requests::default();
        let mut wind_rows = Vec::new();
        let binding = |item: crate::RenderItem| Surface {
            material: materials(item.surface().material),
            tint: pack_unorm8x4(item.surface().tint),
            casts: item.geometry().cast_shadow,
        };
        let slot = &mut self.slots[snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT];
        slot.resources = BuildResources::default();
        let mut missing = BTreeSet::new();
        let mut animated = Vec::new();
        let mut static_placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut placements = Vec::new();
        let origin = snapshot.camera.world_pos;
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
        // FastGeoStaticCluster batches emit contiguous runs of identical (mesh, material, tint, casts).
        // Caching the last touched mesh and resolved surface avoids thousands of HashMap lookups/frame.
        let mut last_touched_mesh: Option<AssetId> = None;
        let mut last_mat: Option<(MaterialKey, RayMaterial)> = None;
        let mut resolve_binding = |item: crate::RenderItem| {
            let key = item.surface().material;
            let material = if let Some((cached_key, cached_mat)) = last_mat
                && cached_key == key
            {
                cached_mat
            } else {
                let slot = materials(key);
                last_mat = Some((key, slot));
                slot
            };
            Surface {
                material,
                tint: pack_unorm8x4(item.surface().tint),
                casts: item.geometry().cast_shadow,
            }
        };
        let mut touch_mesh = |id: AssetId,
                              touched: &mut HashMap<AssetId, u64>,
                              bottom: &HashMap<AssetId, Blas>,
                              missing: &mut BTreeSet<AssetId>| {
            if last_touched_mesh != Some(id) {
                last_touched_mesh = Some(id);
                touched.insert(id, self.epoch);
                if !bottom.contains_key(&id) {
                    missing.insert(id);
                }
            }
        };
        let mut place =
            |id: AssetId, model: Mat4, previous: Mat4, surface: Surface, dynamic: bool| {
                if !id.is_valid() || !is_valid_affine(model) {
                    return;
                }
                touch_mesh(id, &mut self.touched, &self.bottom, &mut missing);
                if dynamic {
                    placements.push((id, model, previous, surface));
                } else {
                    static_placements.push((id, model, surface));
                }
            };
        for item in snapshot.scene.instances() {
            let model = item.model_at(snapshot.camera.world_pos);
            if item.geometry().assembly.is_valid() {
                if let Some(assembly) = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(
                    item.geometry().assembly,
                )) {
                    for p in &assembly.placements {
                        if let Some(part) = assembly.parts.get(p.part_index as usize) {
                            let bone = |base: u32| {
                                if p.bone_index >= item.skin().count {
                                    return Mat4::IDENTITY;
                                }
                                matrices
                                    .get(base.saturating_add(p.bone_index) as usize)
                                    .copied()
                                    .unwrap_or(Mat4::IDENTITY)
                            };
                            let tint = item.surface().tint;
                            place(
                                part.mesh.id,
                                model * bone(item.skin().offset) * p.local_transform,
                                previous_model(item)
                                    * bone(previous_base(item))
                                    * p.local_transform,
                                Surface {
                                    material: materials(MaterialKey::new(part.material.id)),
                                    tint: pack_unorm8x4(std::array::from_fn(|i| {
                                        tint[i] * p.tint[i]
                                    })),
                                    casts: item.geometry().cast_shadow,
                                },
                                item.dynamic() || item.skin().count > 0,
                            );
                        }
                    }
                }
            } else if item.skin().count > 0
                && !item.geometry().wind
                && item.skin().offset as usize + item.skin().count as usize <= uploaded
                && is_valid_affine(model)
                && let Some(mesh) = assets.get(item.geometry().mesh)
                && !mesh.indices.is_empty()
                && mesh.joints.len() == mesh.positions.len()
                && mesh.weights.len() == mesh.positions.len()
            {
                animated.push((item, mesh));
            } else if use_wind
                && item.geometry().wind
                && item.skin().count > 0
                && item.skin().offset.saturating_add(item.skin().count) as usize <= uploaded
                && is_valid_affine(model)
                && model.w_axis.truncate().length() < wind::OUTER
            {
                let id = item.geometry().mesh.id;
                requests.observe(
                    id,
                    item.skin().offset,
                    previous_base(item),
                    item.skin().count,
                    model.w_axis.truncate().length(),
                );
                wind_rows.push((
                    id,
                    item.skin().offset,
                    model,
                    previous_model(item),
                    resolve_binding(item),
                ));
            } else if item.dynamic() {
                place(
                    item.geometry().mesh.id,
                    model,
                    previous_model(item),
                    resolve_binding(item),
                    true,
                );
            } else {
                place(
                    item.geometry().mesh.id,
                    model,
                    model,
                    resolve_binding(item),
                    false,
                );
            }
        }
        for &(id, ..) in &wind_rows {
            self.touched.insert(id, self.epoch);
            if !self.bottom.contains_key(&id) {
                missing.insert(id);
            }
        }
        let mut classify = BTreeSet::new();
        for (item, _) in &animated {
            let id = item.geometry().mesh.id;
            self.touched.insert(id, self.epoch);
            if !self.articulated.contains_key(&id) {
                classify.insert(id);
            }
        }
        // A raster aggregate merges and sometimes simplifies triangles across
        // placements. Its generated mesh is not a new optical surface. Reuse
        // the original BLAS for indexed and clustered sources across all cuts.
        let blocks = &snapshot.scene.static_frame;
        let wind_bases = blocks.valid_wind(uploaded).filter(|_| use_wind);
        let wind_base = wind_bases.map(|(base, _)| base);
        if let Some((base, previous)) = wind_bases {
            let cam = snapshot.camera.world_pos;
            for p in blocks
                .pages
                .iter()
                .chain(&blocks.fast_geo_pages)
                .filter(|p| p.wind)
            {
                let max_d = f64::from(p.radius + wind::OUTER);
                if (p.center - cam).length_squared() >= max_d * max_d {
                    continue;
                }
                let delta = (p.origin - cam).as_vec3();
                for r in p.rows.iter().filter(|r| r.wind_offset != u32::MAX) {
                    let pos = glam::Vec3::new(r.model[0][3], r.model[1][3], r.model[2][3]) + delta;
                    requests.observe(
                        p.mesh,
                        base + r.wind_offset,
                        previous + r.wind_offset,
                        engine_assets::FOLIAGE_BONE_COUNT as u32,
                        pos.length(),
                    );
                }
            }
        }
        for page in blocks
            .all_ray_sources()
            .chain(blocks.prewarm.iter().flat_map(|p| blocks.sources(p)))
        {
            let id = page.mesh;
            let idx = ((id.0 as usize) ^ ((id.0 >> 17) as usize)) & 1023;
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.bottom.contains_key(&id) {
                    missing.insert(id);
                }
            }
        }
        if !missing.is_empty() || !classify.is_empty() {
            let mut input = GeometryInput::default();
            let mut attributes = Vec::new();
            let mut ids = Vec::new();
            for id in missing {
                let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                    continue;
                };
                if mesh.indices.is_empty() || mesh.positions.is_empty() {
                    continue;
                }
                let template = cached_template(&mut self.templates, id, &mesh, dir)?;
                template.append(&mesh, &mut input);
                append_attributes(&template, &mesh, &mut attributes);
                ids.push(id);
            }
            let mut pending = Vec::new();
            for id in classify {
                let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                    continue;
                };
                let Some(parts) = ClusterTemplate::rigid_parts(&mesh, dir)? else {
                    self.articulated.insert(id, Vec::new());
                    continue;
                };
                let mut bones = Vec::with_capacity(parts.len());
                for (joint, template) in parts {
                    template.append(&mesh, &mut input);
                    append_attributes(&template, &mesh, &mut attributes);
                    bones.push(joint);
                }
                pending.push((id, bones));
            }
            if !input.mesh_counts.is_empty() {
                let (resident, builds) =
                    Batch::compile(d, &mut slot.resources, &input, &attributes, None)?;
                let mut addresses = resident.addresses();
                self.bottom.extend(ids.iter().copied().zip(&mut addresses));
                for (id, bones) in pending {
                    self.articulated
                        .insert(id, bones.into_iter().zip(&mut addresses).collect());
                    ids.push(id);
                }
                debug_assert_eq!(addresses.len(), 0);
                drop(addresses);
                for (name, build) in [
                    "MegaGeometryCompileTemplates",
                    "MegaGeometryInstantiateCLAS",
                    "MegaGeometryBuildBLAS",
                ]
                .into_iter()
                .zip(builds)
                {
                    rdg.add_image_system(name, vec![], GpuCommand::acceleration(build), true);
                }
                println!(
                    "[MegaGeometry] {} meshes, {} BLAS, {} templates, {} triangles",
                    ids.len(),
                    input.mesh_counts.len(),
                    input.clusters.len(),
                    input.clusters.iter().map(|c| c.triangles).sum::<u32>()
                );
                self.resident.push((ids, resident));
            }
        }
        let wind_map = slot.wind.record(
            wind::Context {
                device: d,
                graph: rdg,
                assets,
                input: &input,
                templates: &mut self.templates,
                shared_assets: &mut self.shared_wind,
                slot_resources: &mut slot.resources,
                scratch_pool: &mut slot.wind_scratch,
                epoch: self.epoch,
                reads: &mut self.reads,
                stats: &mut self.wind_stats,
            },
            requests,
            &mut self.selected_wind,
        )?;
        let static_rows = blocks
            .pages
            .iter()
            .chain(&blocks.fast_geo_pages)
            .map(|p| p.original_rows as usize)
            .sum::<usize>();
        self.instances.reset(
            static_placements.len()
                + placements.len()
                + animated.len()
                + static_rows
                + wind_rows.len(),
        );
        let instances = &mut self.instances;
        for (id, offset, model, previous, surface) in wind_rows {
            let pose = wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                instances.emit_animated(model, previous, blas, surface);
            }
        }
        // Static FastGeo / ECS placements share contiguous mesh IDs; cache last BLAS lookup
        // and emit directly via `emit_static` (zero motion-delta work).
        let mut last_blas: Option<(AssetId, Option<Blas>)> = None;
        for (id, model, surface) in static_placements {
            let blas = if let Some((cached_id, cached_blas)) = last_blas
                && cached_id == id
            {
                cached_blas
            } else {
                let resolved = self.bottom.get(&id).copied();
                last_blas = Some((id, resolved));
                resolved
            };
            if let Some(blas) = blas {
                instances.emit(model, blas, surface);
            }
        }
        for (id, model, previous, surface) in placements {
            if let Some(&blas) = self.bottom.get(&id) {
                instances.emit_animated(model, previous, blas, surface);
            }
        }
        // Rigid shells share one immutable geometry allocation across actors
        // and frames. The TLAS uses exactly the palette uploaded for raster.
        animated.retain(|(item, _)| {
            let Some(parts) = self.articulated.get(&item.geometry().mesh.id) else {
                return true;
            };
            let skin = item.skin();
            let start = skin.offset as usize;
            let palette = &snapshot.scene.skin_matrices[start..start + skin.count as usize];
            !instance_parts(
                parts,
                item.model_at(snapshot.camera.world_pos),
                palette,
                &mut |model, b, joint| {
                    let previous =
                        previous_model(*item) * matrices[(previous_base(*item) + joint) as usize];
                    instances.emit_animated(model, previous, b, binding(*item));
                },
            )
        });
        if !animated.is_empty() {
            // Keep the batch ordering independent of entity iteration order.
            animated.sort_by_key(|(item, _)| item.geometry().mesh.id);
            let poses = animated
                .iter()
                .map(|(i, m)| Pose {
                    id: i.geometry().mesh.id,
                    mesh: m,
                    range: [i.skin().offset, i.skin().count],
                    previous: previous_base(*i),
                    strength: 1.,
                })
                .collect::<Vec<_>>();
            let changed = slot.skin.as_ref().is_none_or(|b| !b.matches(&poses));
            if changed {
                slot.skin = Some(SkinnedBatch::new(d, &poses, dir, &mut self.templates)?);
            }
            let batch = slot.skin.as_mut().unwrap();
            batch.record(rdg, &poses, skin, changed, &mut self.reads)?;
            for ((item, _), blas) in animated.iter().zip(batch.resident.addresses()) {
                instances.emit_animated(
                    item.model_at(origin),
                    previous_model(*item),
                    blas,
                    binding(*item),
                );
            }
        }
        static_emit::emit_static_pages(
            blocks,
            &self.bottom,
            &wind_map,
            wind_base,
            snapshot.camera.world_pos,
            materials,
            workers,
            prep_epoch,
            &mut self.static_emit_cache,
            instances,
            &mut self.wind_stats[2],
        )?;
        let (address, buffer) = instances.upload(d, &mut slot.bindings)?;
        self.bindings = address;
        self.fixed_opaque = instances.fixed_opaque;
        self.cutouts = if instances.needs_coverage { address } else { 0 };
        self.reads.push(buffer);
        for (_, batch) in &self.resident {
            self.reads.extend(batch.handles());
        }
        if let Some(frame) = rdg.resources_mut().and_then(|r| {
            r.as_any_mut()
                .downcast_mut::<engine_rhi_vulkan::ResourceFrame>()
        }) {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "ClusterAddresses", "Graphics");
            slot.resources.declare(frame, site)?;
            slot.wind_scratch.declare(frame, site)?;
            frame.buffer(buffer, site, false)?;
            for (_, resident) in &self.resident {
                resident.declare(frame, site)?;
            }
        }
        let build = RayTopLevel::prepare(d, &mut slot.top, instances.tlas_slice())?;
        rdg.add_image_system(
            "MegaGeometryBuildTLAS",
            vec![],
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        Ok(())
    }
}
