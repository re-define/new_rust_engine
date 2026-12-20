//! Mesh-local cluster geometry is shared by all placements. A camera-relative
//! TLAS is rebuilt into the retired frame slot; BLAS addresses remain stable.
mod khr_blas;
mod surfaces;
mod wind;

pub use khr_blas::{FarFieldTlas, FarFieldTlasConfig, KhrBlasPool};

use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot,
    cluster_templates::ClusterTemplate, snapshot::pack_unorm8x4,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MaterialKey, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferHandle, BufferUsage, GeometryInstanceFlags, PipelineHandle};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::Arc,
};
use surfaces::{Batch, Blas, Instances, Surface, append_attributes};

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
}
fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
}

/// Fast row-major 3×4 affine transform + 3×3 determinant check directly from `StaticRow::model`,
/// avoiding per-instance `Mat4` construction, 4×4 determinant, and transpose round-trips.
#[inline]
fn static_row_transform(m: [[f32; 4]; 3], delta: glam::Vec3) -> Option<[f32; 12]> {
    let [r0, r1, r2] = m;
    let out = [
        r0[0],
        r0[1],
        r0[2],
        r0[3] + delta.x,
        r1[0],
        r1[1],
        r1[2],
        r1[3] + delta.y,
        r2[0],
        r2[1],
        r2[2],
        r2[3] + delta.z,
    ];
    if !out.iter().all(|v| v.is_finite()) {
        return None;
    }
    let det = r0[0] * (r1[1] * r2[2] - r1[2] * r2[1]) - r0[1] * (r1[0] * r2[2] - r1[2] * r2[0])
        + r0[2] * (r1[0] * r2[1] - r1[1] * r2[0]);
    (det.abs() >= 1e-12).then_some(out)
}

fn cached_template(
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
        let mut placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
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
        let mut place = |id: AssetId, model: Mat4, previous: Mat4, surface: Surface| {
            if !id.is_valid() || !model.is_finite() || model.determinant().abs() < 1e-12 {
                return;
            }
            self.touched.insert(id, self.epoch);
            if !self.bottom.contains_key(&id) {
                missing.insert(id);
            }
            placements.push((id, model, previous, surface));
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
                            );
                        }
                    }
                }
            } else if item.skin().count > 0
                && !item.geometry().wind
                && item.skin().offset as usize + item.skin().count as usize <= uploaded
                && model.is_finite()
                && model.determinant().abs() >= 1e-12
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
                && model.is_finite()
                && model.determinant().abs() >= 1e-12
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
                    binding(item),
                ));
            } else {
                place(
                    item.geometry().mesh.id,
                    model,
                    previous_model(item),
                    binding(item),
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
            for p in blocks.pages.iter().filter(|p| p.wind) {
                let delta = (p.origin - snapshot.camera.world_pos).as_vec3();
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
            .pages
            .iter()
            .chain(&blocks.prewarm)
            .flat_map(|p| blocks.sources(p))
        {
            self.touched.insert(page.mesh, self.epoch);
            if !self.bottom.contains_key(&page.mesh) {
                missing.insert(page.mesh);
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
                    rdg.add_image_system(name, vec![], GpuCommand::Acceleration(build), true);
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
            .map(|p| p.original_rows as usize)
            .sum::<usize>();
        let mut instances =
            Instances::new(placements.len() + animated.len() + static_rows + wind_rows.len());
        for (id, offset, model, previous, surface) in wind_rows {
            let pose = wind_map.get(&(id, offset));
            self.wind_stats[2] += u32::from(pose.is_some());
            if let Some(&blas) = pose.or_else(|| self.bottom.get(&id)) {
                instances.emit_animated(model, previous, blas, surface);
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
            batch.record(rdg, &poses, skin, changed, &mut self.reads, false)?;
            for ((item, _), blas) in animated.iter().zip(batch.resident.addresses()) {
                instances.emit_animated(
                    item.model_at(origin),
                    previous_model(*item),
                    blas,
                    binding(*item),
                );
            }
        }
        // Static blocks come last so they never grow the sparse motion index.
        // Pre-resolve page metadata once, then assemble RayInstance + Binding rows
        // directly from row-major 3×4 StaticRow matrices in parallel across workers.
        struct StaticPageJob<'a> {
            page: &'a crate::static_scene::StaticPage,
            blas: Blas,
            delta: glam::Vec3,
            surface: Surface,
        }
        let mut page_jobs = Vec::new();
        let mut static_row_total = 0usize;
        for page in blocks.pages.iter().flat_map(|p| blocks.sources(p)) {
            if let Some(&blas) = self.bottom.get(&page.mesh) {
                static_row_total += page.rows.len();
                page_jobs.push(StaticPageJob {
                    page,
                    blas,
                    delta: (page.origin - snapshot.camera.world_pos).as_vec3(),
                    surface: Surface {
                        material: materials(MaterialKey::new(page.material)),
                        tint: page.tint,
                        casts: page.cast_shadow,
                    },
                });
            }
        }
        if static_row_total >= 512 && page_jobs.len() > 1 && workers.total_slots() > 1 {
            let chunks = workers.try_map_chunks(&page_jobs, |chunk, _| -> Result<_> {
                let cap: usize = chunk.iter().map(|j| j.page.rows.len()).sum();
                let mut tlas = Vec::with_capacity(cap);
                let mut rows = Vec::with_capacity(cap);
                let mut needs_coverage = false;
                let mut fixed_opaque = true;
                let mut wind_hits = 0u32;
                for job in chunk {
                    let mask = 2 | u32::from(job.surface.casts);
                    let flags = if job.surface.material.cutout {
                        GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
                    } else {
                        0
                    };
                    let page_coverage = job.surface.material.cutout && job.surface.casts;
                    let page_fixed_opaque =
                        !job.surface.material.cutout && !job.surface.material.interpreted;
                    let use_page_wind = wind_base.filter(|_| job.page.wind);
                    for row in &job.page.rows {
                        if let Some(xform) = static_row_transform(row.model, job.delta) {
                            let pose = use_page_wind
                                .filter(|_| row.wind_offset != u32::MAX)
                                .and_then(|base| {
                                    wind_map.get(&(job.page.mesh, base + row.wind_offset))
                                });
                            wind_hits += u32::from(pose.is_some());
                            let blas = pose.copied().unwrap_or(job.blas);
                            needs_coverage |= page_coverage;
                            fixed_opaque &= page_fixed_opaque;
                            tlas.push(RayInstance {
                                transform: xform,
                                id_and_mask: mask << 24,
                                flags,
                                blas: blas.address,
                            });
                            rows.push(surfaces::Binding {
                                batch: blas.data,
                                material: job.surface.material.slot,
                                tint: job.surface.tint,
                            });
                        }
                    }
                }
                Ok((tlas, rows, needs_coverage, fixed_opaque, wind_hits))
            })?;
            for (tlas_chunk, rows_chunk, cov, fixed, hits) in chunks {
                self.wind_stats[2] += hits;
                instances.extend_static_chunk(tlas_chunk, rows_chunk, cov, fixed);
            }
        } else {
            for job in &page_jobs {
                let use_page_wind = wind_base.filter(|_| job.page.wind);
                for row in &job.page.rows {
                    if let Some(xform) = static_row_transform(row.model, job.delta) {
                        let pose = use_page_wind
                            .filter(|_| row.wind_offset != u32::MAX)
                            .and_then(|base| {
                                wind_map.get(&(job.page.mesh, base + row.wind_offset))
                            });
                        self.wind_stats[2] += u32::from(pose.is_some());
                        instances.emit_raw(xform, pose.copied().unwrap_or(job.blas), job.surface);
                    }
                }
            }
        }
        let (address, buffer) = instances.upload(d, &mut slot.bindings)?;
        self.bindings = address;
        self.fixed_opaque = instances.fixed_opaque;
        self.cutouts = if instances.needs_coverage { address } else { 0 };
        self.reads.push(buffer);
        for (_, batch) in &self.resident {
            self.reads.extend(batch.handles());
        }
        if let Some(frame) = rdg.resources_mut() {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "ClusterAddresses", "Graphics");
            slot.resources.declare(frame, site)?;
            slot.wind_scratch.declare(frame, site)?;
            frame.buffer(buffer, site, false)?;
            for (_, resident) in &self.resident {
                resident.declare(frame, site)?;
            }
        }
        let build = RayTopLevel::prepare(d, &mut slot.top, &instances.tlas)?;
        rdg.add_image_system(
            "MegaGeometryBuildTLAS",
            vec![],
            GpuCommand::Acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        Ok(())
    }

    /// Standard Vulkan KHR triangle BLAS + TLAS fallback path for GPUs without `VK_NV_cluster_acceleration_structure`
    /// (AMD RDNA2/3/4, Intel Arc, RTX 20/30), including optional far-field HLOD TLAS separation.
    fn prepare_standard_khr(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();
        let origin = snapshot.camera.world_pos;
        let mut blas_builds = Vec::new();
        let mut instances = Instances::new(snapshot.scene.entity_instance_count());
        let mut far_instances = Vec::new();

        for item in snapshot.scene.instances() {
            let model = item.model_at(origin);
            let id = item.geometry().mesh.id;
            if !id.is_valid() || !model.is_finite() || model.determinant().abs() < 1e-12 {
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
            let Some(blas) =
                self.khr_pool
                    .ensure_static(d, id, &mesh, !mat.cutout, &mut blas_builds)?
            else {
                continue;
            };
            let dist = model.w_axis.truncate().length();
            if self
                .far_field_config
                .includes_far(dist, item.bounds().radius)
            {
                let mask = 2 | u32::from(surface.casts);
                far_instances.push(RayInstance {
                    transform: transform(model),
                    id_and_mask: (far_instances.len() as u32) | (mask << 24),
                    flags: 0,
                    blas: blas.address,
                });
            }
            if dist <= self.far_field_config.handoff_end_m || !self.far_field_config.enabled {
                let prev = if item.motion_valid() {
                    item.previous_model_at(origin)
                } else {
                    model
                };
                instances.emit_animated(model, prev, blas, surface);
            }
        }

        let blocks = &snapshot.scene.static_frame;
        for page in blocks.pages.iter().flat_map(|p| blocks.sources(p)) {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(page.mesh)) else {
                continue;
            };
            self.touched.insert(page.mesh, self.epoch);
            let mat = (input.materials)(MaterialKey::new(page.material));
            let surface = Surface {
                material: mat,
                tint: page.tint,
                casts: page.cast_shadow,
            };
            let Some(blas) =
                self.khr_pool
                    .ensure_static(d, page.mesh, &mesh, !mat.cutout, &mut blas_builds)?
            else {
                continue;
            };
            let delta = (page.origin - origin).as_vec3();
            for row in &page.rows {
                if let Some(xform) = static_row_transform(row.model, delta) {
                    instances.emit_raw(xform, blas, surface);
                }
            }
        }

        for build in blas_builds {
            rdg.add_image_system(
                "RaySceneBuildKhrBLAS",
                vec![],
                GpuCommand::Acceleration(build),
                true,
            );
        }

        let (address, buffer) = instances.upload(d, &mut slot.bindings)?;
        self.bindings = address;
        self.fixed_opaque = instances.fixed_opaque;
        self.cutouts = if instances.needs_coverage { address } else { 0 };
        self.reads.push(buffer);
        self.reads.extend(self.khr_pool.handles());
        if let Some(frame) = rdg.resources_mut() {
            let site = engine_rhi_vulkan::ResourceSite::new("RayScene", "KhrBlasPool", "Graphics");
            frame.buffer(buffer, site, false)?;
            self.khr_pool.declare(frame, site)?;
        }
        let build = RayTopLevel::prepare(d, &mut slot.top, &instances.tlas)?;
        rdg.add_image_system(
            "RaySceneBuildKhrTLAS",
            vec![],
            GpuCommand::Acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.far_field.prepare(d, rdg, frame_slot, &far_instances)?;
        Ok(())
    }
}

/// Validate the complete palette before emitting the first part. An
/// invalid joint or a collapsed transform needs the skinned BLAS fallback.
fn instance_parts<T: Copy>(
    parts: &[(u32, T)],
    model: Mat4,
    palette: &[Mat4],
    mut emit: impl FnMut(Mat4, T, u32),
) -> bool {
    if parts.is_empty()
        || parts.iter().any(|&(index, _)| {
            palette.get(index as usize).is_none_or(|bone| {
                let joint = model * *bone;
                !joint.is_finite() || joint.determinant().abs() < 1e-12
            })
        })
    {
        return false;
    }
    for &(index, blas) in parts {
        emit(model * palette[index as usize], blas, index);
    }
    true
}

#[derive(Clone, Copy)]
struct Pose<'a> {
    id: AssetId,
    mesh: &'a MeshAsset,
    range: [u32; 2],
    previous: u32,
    strength: f32,
}

/// One copy per frame slot. Only the pose table is uploaded each frame.
/// As long as the mesh sequence is unchanged the NV templates, input
/// addresses and scratch allocation can be used again after slot retirement.
struct SkinnedBatch {
    meshes: Vec<AssetId>,
    bind: GpuBuffer,
    actors: GpuBuffer,
    positions: GpuBuffer,
    vertex_count: u32,
    resources: BuildResources,
    resident: Batch,
    commands: [AccelerationBuild; 3],
}
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BindVertex {
    position: [f32; 3],
    skin: crate::GpuSkinVertex,
    actor: u32,
    normal: u32,
}
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SkinPush {
    input: u64,
    actors: u64,
    matrices: u64,
    output: u64,
    count: u32,
    vertex_count: u32,
    pose_stride: u32,
    _pad: u32,
}
impl SkinnedBatch {
    fn matches(&self, poses: &[Pose<'_>]) -> bool {
        self.meshes.iter().copied().eq(poses.iter().map(|p| p.id))
    }
    fn new(
        d: &Arc<VulkanDevice>,
        items: &[Pose<'_>],
        dir: Option<&Path>,
        templates: &mut HashMap<AssetId, Arc<ClusterTemplate>>,
    ) -> Result<Self> {
        use engine_rhi_vulkan::MemoryLocation::*;
        let mut data = GeometryInput::default();
        let mut input = Vec::new();
        let mut attributes = Vec::new();
        for (actor, pose) in items.iter().enumerate() {
            let mesh = pose.mesh;
            let t = cached_template(templates, pose.id, mesh, dir)?;
            t.append(mesh, &mut data);
            append_attributes(&t, mesh, &mut attributes);
            input.extend(t.vertices.iter().map(|&v| {
                let i = v as usize;
                BindVertex {
                    position: mesh.positions[i],
                    skin: engine_assets::pack_skin_vertex(mesh.joints[i], mesh.weights[i]),
                    actor: actor as u32,
                    normal: engine_assets::pack_oct_normal_snorm16x2(
                        mesh.normals.get(i).copied().unwrap_or([0., 1., 0.]),
                    ),
                }
            }));
        }
        let storage = BufferUsage::STORAGE_BUFFER;
        let bytes = bytemuck::cast_slice(&input);
        let mut bind = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "CLAS bind vertices",
            bytes.len() as u64,
            storage,
            CpuToGpu,
        )?;
        bind.write_mapped(0, bytes)?;
        let actors = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "CLAS pose ranges",
            items.len() as u64 * 16,
            storage,
            CpuToGpu,
        )?;
        let vertex_count = u32::try_from(input.len())?;
        let positions = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "Skinned CLAS vertices",
            // Current positions, packed normals and previous-minus-current positions.
            u64::from(vertex_count) * 28,
            storage | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            GpuOnly,
        )?;
        let mut resources = BuildResources::default();
        let (resident, commands) =
            Batch::compile(d, &mut resources, &data, &attributes, Some(&positions))?;
        Ok(Self {
            meshes: items.iter().map(|i| i.id).collect(),
            bind,
            actors,
            positions,
            vertex_count,
            resources,
            resident,
            commands,
        })
    }

    fn record(
        &mut self,
        rdg: &mut GpuSystemGraph,
        items: &[Pose<'_>],
        (pipeline, matrices): (PipelineHandle, u64),
        compile: bool,
        reads: &mut Vec<BufferHandle>,
        wind: bool,
    ) -> Result<()> {
        let ranges: Vec<_> = items
            .iter()
            .map(|i| [i.range[0], i.range[1], i.strength.to_bits(), i.previous])
            .collect();
        self.actors.write_mapped(0, bytemuck::cast_slice(&ranges))?;
        let out = rdg.track_buffer(self.positions.handle);
        let pc = SkinPush {
            input: self.bind.device_address,
            actors: self.actors.device_address,
            matrices,
            output: self.positions.device_address,
            count: self.vertex_count,
            vertex_count: 0,
            pose_stride: 0,
            _pad: 0,
        };
        let groups = self.vertex_count.div_ceil(128);
        rdg.add_system(
            if wind {
                "MegaGeometryWindVertices"
            } else {
                "MegaGeometrySkinVertices"
            },
            RdgQueue::Graphics,
            vec![],
            vec![(out, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::compute(
                pipeline,
                &pc,
                [groups.min(65535), groups.div_ceil(65535), 1],
            ),
            false,
        );
        let names = if wind {
            [
                "MegaGeometryCompileWindTemplates",
                "MegaGeometryInstantiateWindCLAS",
                "MegaGeometryBuildWindBLAS",
            ]
        } else {
            [
                "MegaGeometryCompileSkinTemplates",
                "MegaGeometryInstantiateSkinCLAS",
                "MegaGeometryBuildSkinBLAS",
            ]
        };
        for (i, name) in names.iter().enumerate() {
            if !compile && i == 0 {
                continue;
            }
            let inputs = if i < 2 {
                vec![(out, RdgBufferUsage::AccelerationInput)]
            } else {
                vec![]
            };
            rdg.add_system(
                name,
                RdgQueue::Graphics,
                vec![],
                inputs,
                GpuCommand::Acceleration(self.commands[i].clone()),
                true,
            );
        }
        if let Some(frame) = rdg.resources_mut() {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "SkinnedClusters", "Graphics");
            frame.device_address(matrices, 1, site, false)?;
            frame.buffer(self.bind.handle, site, false)?;
            frame.buffer(self.actors.handle, site, false)?;
            frame.buffer(self.positions.handle, site, true)?;
            self.resources.declare(frame, site)?;
            self.resident.declare(frame, site)?;
        }
        reads.extend(self.resident.handles());
        reads.push(self.positions.handle);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn articulated_instances_are_all_or_nothing_and_match_palette_skinning() {
        use glam::Vec3;
        let model = Mat4::from_rotation_y(0.75) * Mat4::from_translation(Vec3::Z * 11.);
        let parts = [(0, 15), (2, 21)];
        let mut pose = [
            Mat4::IDENTITY,
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::X),
        ];
        let mut output = Vec::new();
        let mut emit = |m: Mat4, b, joint| output.push((m, b, joint));
        assert!(!instance_parts(&[], model, &pose, &mut emit));
        assert!(!instance_parts(&parts, model, &pose[..2], &mut emit));
        let wrist = pose[2];
        pose[2] = Mat4::ZERO;
        assert!(!instance_parts(&parts, model, &pose, &mut emit));
        pose[2] = wrist;
        assert!(instance_parts(&parts, model, &pose, &mut emit));
        assert_eq!(output, vec![(model, 15, 0), (model * wrist, 21, 2)]);
    }

    #[test]
    fn removing_a_sibling_cannot_invalidate_a_reloaded_blas() {
        let a = AssetId::from_path("a");
        let b = AssetId::from_path("b");
        let mut table = HashMap::from([(a, 1), (b, 2)]);
        let mut group = vec![a, b];
        assert!(!detach(&mut table, &mut group, |id| id == a));
        assert_eq!(table, HashMap::from([(b, 2)]));
        table.insert(a, 3);
        assert!(detach(&mut table, &mut group, |id| id == b));
        assert_eq!(table, HashMap::from([(a, 3)]));
        assert!(detach(&mut table, &mut vec![a], |_| true));
        assert!(table.is_empty());
    }

    #[test]
    fn fast_static_row_transform_matches_mat4_roundtrip() {
        use crate::static_scene::StaticRow;
        use glam::{DVec3, Quat, Vec3};
        let rot = Mat4::from_scale_rotation_translation(
            Vec3::new(1.2, 0.85, 2.1),
            Quat::from_euler(glam::EulerRot::YXZ, 0.7, -0.3, 0.2),
            Vec3::new(14.5, -3.25, 88.0),
        );
        let row = StaticRow {
            model: crate::snapshot::mat4_to_rows3(rot),
            bounds: [0.0; 4],
            radius_floor: 0.0,
            wind_offset: u32::MAX,
        };
        let delta = DVec3::new(-120.25, 4.5, 67.75);
        let expected = transform(row.model_at(delta));
        let fast = static_row_transform(row.model, delta.as_vec3()).expect("valid affine");
        for (a, b) in expected.iter().zip(fast.iter()) {
            assert!((a - b).abs() < 1e-6, "mismatch {a} vs {b}");
        }
        // Degenerate zero-scale transform must be rejected.
        let singular = [[0.0; 4]; 3];
        assert!(static_row_transform(singular, Vec3::ZERO).is_none());
    }
}
