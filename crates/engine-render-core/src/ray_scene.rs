//! Mesh-local cluster geometry is shared by all placements. A camera-relative
//! TLAS is rebuilt into the retired frame slot; BLAS addresses remain stable.
use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot,
    cluster_templates::ClusterTemplate,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi_vulkan::{GpuBuffer, MAX_FRAMES_IN_FLIGHT, VulkanDevice, mega::*, vk};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::Arc,
};

#[derive(Default)]
struct Slot {
    top: Option<RayTopLevel>,
    skin: Option<SkinnedBatch>,
    resources: BuildResources,
}
#[derive(Default)]
pub struct RayScene {
    slots: [Slot; MAX_FRAMES_IN_FLIGHT],
    resident: Vec<(Vec<AssetId>, ResidentClusters)>,
    bottom: HashMap<AssetId, u64>,
    epoch: u64,
    touched: HashMap<AssetId, u64>,
    pub tlas: u64,
}
fn transform(model: Mat4) -> [f32; 12] {
    let cols = model.transpose().to_cols_array();
    cols[..12].try_into().unwrap()
}
// Multiple BLAS live in one immutable GPU allocation. Detach only the keys
// that disappeared. Retire the allocation after its last live key leaves.
fn detach(
    bottom: &mut HashMap<AssetId, u64>,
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

impl RayScene {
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
        for (_, resident) in self
            .resident
            .extract_if(.., |(meshes, _)| detach(&mut self.bottom, meshes, dirty))
        {
            deferred.push(retire, resident);
        }
        for slot in &mut self.slots {
            // Skin batches share vertex offsets and are rebuilt as a unit.
            if let Some(batch) = slot
                .skin
                .take_if(|batch| batch.meshes.iter().copied().any(dirty))
            {
                deferred.push(retire, batch);
            }
        }
    }

    pub fn prepare(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        dir: Option<&Path>,
        skin: (vk::Pipeline, u64),
    ) -> Result<()> {
        let slot = &mut self.slots[snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT];
        slot.resources = BuildResources::default();
        let mut missing = BTreeSet::new();
        let mut animated = Vec::new();
        let mut placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut place = |id: AssetId, model: Mat4| {
            if !id.is_valid() || !model.is_finite() || model.determinant().abs() < 1e-12 {
                return;
            }
            self.touched.insert(id, self.epoch);
            if !self.bottom.contains_key(&id) {
                missing.insert(id);
            }
            placements.push((id, model));
        };
        for item in snapshot.scene.instances() {
            if !item.geometry().cast_shadow {
                continue;
            }
            let model = item.model_at(snapshot.camera.world_pos);
            if item.geometry().assembly.is_valid() {
                if let Some(assembly) = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(
                    item.geometry().assembly,
                )) {
                    for p in &assembly.placements {
                        if let Some(part) = assembly.parts.get(p.part_index as usize) {
                            let bone = if p.bone_index < item.skin().count {
                                snapshot
                                    .scene
                                    .skin_matrices
                                    .get((item.skin().offset + p.bone_index) as usize)
                                    .copied()
                                    .unwrap_or(Mat4::IDENTITY)
                            } else {
                                Mat4::IDENTITY
                            };
                            place(part.mesh.id, model * bone * p.local_transform);
                        }
                    }
                }
            } else if item.skin().count > 0
                && !item.geometry().wind
                && item.skin().offset as usize + item.skin().count as usize
                    <= snapshot
                        .scene
                        .skin_matrices
                        .len()
                        .min(crate::GpuSceneCache::MAX_SKIN_MATRICES)
                && model.is_finite()
                && model.determinant().abs() >= 1e-12
                && let Some(mesh) = assets.get(item.geometry().mesh)
                && !mesh.indices.is_empty()
                && mesh.joints.len() == mesh.positions.len()
                && mesh.weights.len() == mesh.positions.len()
            {
                animated.push((item, mesh));
            } else {
                place(item.geometry().mesh.id, model);
            }
        }
        for (item, _) in &animated {
            self.touched.insert(item.geometry().mesh.id, self.epoch);
        }
        // A raster aggregate merges and sometimes simplifies triangles across
        // placements. Its generated mesh is not a new optical surface. Reuse
        // the original BLAS for indexed and clustered sources across all cuts.
        let blocks = &snapshot.scene.static_frame;
        for page in blocks
            .pages
            .iter()
            .chain(&blocks.prewarm)
            .flat_map(|p| blocks.sources(p))
        {
            if !page.cast_shadow {
                continue;
            }
            self.touched.insert(page.mesh, self.epoch);
            if !self.bottom.contains_key(&page.mesh) {
                missing.insert(page.mesh);
            }
        }
        if !missing.is_empty() {
            let mut input = GeometryInput::default();
            let mut ids = Vec::new();
            for id in missing {
                let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                    continue;
                };
                if mesh.indices.is_empty() || mesh.positions.is_empty() {
                    continue;
                }
                ClusterTemplate::load(&mesh, dir)?.append(&mesh, &mut input);
                ids.push(id);
            }
            if !ids.is_empty() {
                let (resident, builds) = slot.resources.compile(d, &input, None)?;
                self.bottom.extend(
                    ids.iter()
                        .copied()
                        .zip(resident.bottom_addresses.iter().copied()),
                );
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
                    "[MegaGeometry] {} meshes, {} templates, {} triangles",
                    ids.len(),
                    input.clusters.len(),
                    input.clusters.iter().map(|c| c.triangles).sum::<u32>()
                );
                self.resident.push((ids, resident));
            }
        }
        let static_rows = blocks
            .pages
            .iter()
            .filter(|p| p.cast_shadow)
            .map(|p| p.original_rows as usize)
            .sum::<usize>();
        let mut instances = Vec::with_capacity(placements.len() + animated.len() + static_rows);
        let mut emit = |model: Mat4, blas| {
            instances.push(RayInstance {
                transform: transform(model),
                id_and_mask: 0xff000000,
                flags: 0,
                blas,
            });
        };
        for (id, model) in placements {
            if let Some(&blas) = self.bottom.get(&id) {
                emit(model, blas);
            }
        }
        // Wind uses the same rigid shadow template as entity-backed foliage.
        for page in blocks.pages.iter().flat_map(|p| blocks.sources(p)) {
            if page.cast_shadow
                && let Some(&blas) = self.bottom.get(&page.mesh)
            {
                let delta = page.origin - snapshot.camera.world_pos;
                for row in &page.rows {
                    let model = row.model_at(delta);
                    if model.is_finite() && model.determinant().abs() >= 1e-12 {
                        emit(model, blas);
                    }
                }
            }
        }
        if !animated.is_empty() {
            // Keep the batch ordering independent of entity iteration order.
            animated.sort_by_key(|(item, _)| item.geometry().mesh.id);
            let changed = slot.skin.as_ref().is_none_or(|batch| {
                batch
                    .meshes
                    .iter()
                    .copied()
                    .ne(animated.iter().map(|(i, _)| i.geometry().mesh.id))
            });
            if changed {
                slot.skin = Some(SkinnedBatch::new(d, &animated, dir)?);
            }
            let batch = slot.skin.as_mut().unwrap();
            batch.record(rdg, &animated, skin, changed)?;
            if let Some(frame) = rdg.resources_mut() {
                let site =
                    engine_rhi_vulkan::ResourceSite::new("RayScene", "SkinnedClusters", "Graphics");
                frame.device_address(skin.1, 1, site, false)?;
                frame.buffer(batch.bind.handle, site, false)?;
                frame.buffer(batch.actors.handle, site, false)?;
                frame.buffer(batch.positions.handle, site, true)?;
                batch.resources.declare(frame, site)?;
                batch.resident.declare(frame, site)?;
            }
            for ((item, _), &blas) in animated.iter().zip(&batch.resident.bottom_addresses) {
                instances.push(RayInstance {
                    transform: transform(item.model_at(snapshot.camera.world_pos)),
                    id_and_mask: 0xff000000,
                    flags: 0,
                    blas,
                });
            }
        }
        if let Some(frame) = rdg.resources_mut() {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "ClusterAddresses", "Graphics");
            slot.resources.declare(frame, site)?;
            for (_, resident) in &self.resident {
                resident.declare(frame, site)?;
            }
        }
        let build = RayTopLevel::prepare(d, &mut slot.top, &instances)?;
        rdg.add_image_system(
            "MegaGeometryBuildTLAS",
            vec![],
            GpuCommand::Acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        Ok(())
    }
}

type Actor<'a> = (crate::RenderItem<'a>, Arc<MeshAsset>);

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
    resident: ResidentClusters,
    commands: [AccelerationBuild; 3],
}
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BindVertex {
    position: [f32; 3],
    skin: crate::GpuSkinVertex,
    actor: u32,
}
impl SkinnedBatch {
    fn new(d: &Arc<VulkanDevice>, items: &[Actor], dir: Option<&Path>) -> Result<Self> {
        use engine_rhi_vulkan::MemoryLocation::*;
        let mut topology = HashMap::new();
        let mut data = GeometryInput::default();
        let mut input = Vec::new();
        for (actor, (item, mesh)) in items.iter().enumerate() {
            let t = match topology.entry(item.geometry().mesh.id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(ClusterTemplate::load(mesh, dir)?)
                }
            };
            t.append(mesh, &mut data);
            input.extend(t.vertices.iter().map(|&v| {
                let i = v as usize;
                BindVertex {
                    position: mesh.positions[i],
                    skin: engine_assets::pack_skin_vertex(mesh.joints[i], mesh.weights[i]),
                    actor: actor as u32,
                }
            }));
        }
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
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
            items.len() as u64 * 8,
            storage,
            CpuToGpu,
        )?;
        let vertex_count = u32::try_from(input.len())?;
        let positions = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "Skinned CLAS vertices",
            u64::from(vertex_count) * 12,
            storage | vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR,
            GpuOnly,
        )?;
        let mut resources = BuildResources::default();
        let (resident, commands) = resources.compile(d, &data, Some(&positions))?;
        Ok(Self {
            meshes: items.iter().map(|(i, _)| i.geometry().mesh.id).collect(),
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
        items: &[Actor],
        (pipeline, matrices): (vk::Pipeline, u64),
        compile: bool,
    ) -> Result<()> {
        let ranges: Vec<_> = items
            .iter()
            .map(|(i, _)| [i.skin().offset, i.skin().count])
            .collect();
        self.actors.write_mapped(0, bytemuck::cast_slice(&ranges))?;
        let out = rdg.track_buffer(self.positions.handle);
        let pc = [
            self.bind.device_address,
            self.actors.device_address,
            matrices,
            self.positions.device_address,
            u64::from(self.vertex_count),
        ];
        let groups = self.vertex_count.div_ceil(128);
        rdg.add_system(
            "MegaGeometrySkinVertices",
            RdgQueue::Graphics,
            vec![],
            vec![(out, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::Compute {
                pipeline,
                push_constants: bytemuck::cast_slice(&pc).to_vec(),
                groups: [groups.min(65535), groups.div_ceil(65535), 1],
            },
            false,
        );
        for (i, name) in [
            "MegaGeometryCompileSkinTemplates",
            "MegaGeometryInstantiateSkinCLAS",
            "MegaGeometryBuildSkinBLAS",
        ]
        .iter()
        .enumerate()
        {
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
