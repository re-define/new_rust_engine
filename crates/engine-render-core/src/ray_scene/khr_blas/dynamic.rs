//! Exact-pose KHR BLAS reuse. An in-flight pose is read-only until its submission retires.

use super::{Blas, KhrBlasEntry, skin_mesh_positions, surface_attributes, surface_header};
use anyhow::Result;
use engine_assets::MeshAsset;
use engine_core::AssetId;
use engine_rhi::{BufferUsage, ResourceAuditFrame, ResourceSiteDesc};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, KhrBlasIndices, KhrBlasTemplate,
    MAX_FRAMES_IN_FLIGHT, MemoryClass, MemoryLocation, VulkanDevice, mega::AccelerationBuild,
};
use glam::Mat4;
use std::{collections::HashMap, sync::Arc};

/// A slot is handed to us only after its previous submission's graphics timeline completed.
/// Submission order, unlike simulation frame IDs, survives skipped ticks and multiple views.
#[derive(Default)]
struct Submissions {
    current: u64,
    completed: u64,
    slots: [u64; MAX_FRAMES_IN_FLIGHT],
}

impl Submissions {
    fn acquire(&mut self, slot: usize) {
        self.completed = self.completed.max(self.slots[slot]);
        self.current += 1;
        self.slots[slot] = self.current;
    }
}

struct Pose {
    entry: KhrBlasEntry,
    last_use: u64,
}

struct PoseSet {
    // Sequential BLAS commands share the template's scratch and size query. The Vulkan
    // recorder inserts an AS-build read/write barrier after each individual command.
    template: KhrBlasTemplate,
    last_build: u64,
    // Borrow the snapshot's bytes on lookup. Equal offsets across snapshots do not imply
    // equal poses, and matching hashes alone must never alias different palettes.
    resident: HashMap<Box<[u8]>, Pose>,
    free: Vec<(Box<[u8]>, KhrBlasEntry)>,
}

impl PoseSet {
    fn new(indices: &KhrBlasIndices, vertex_count: usize, opaque: bool) -> Result<Self> {
        Ok(Self {
            template: KhrBlasTemplate::new(indices, vertex_count, opaque)?,
            last_build: 0,
            resident: HashMap::new(),
            free: Vec::new(),
        })
    }

    fn mark(&mut self, palette: &[Mat4], submission: u64) -> Option<Blas> {
        let cached = self
            .resident
            .get_mut(bytemuck::cast_slice::<_, u8>(palette))?;
        cached.last_use = submission;
        Some(cached.entry.binding())
    }

    fn recycle(&mut self, completed: u64) {
        self.free.extend(
            self.resident
                .extract_if(|_, pose| pose.last_use <= completed)
                .map(|(key, pose)| (key, pose.entry)),
        );
    }
}

struct MeshPoses {
    indices: KhrBlasIndices,
    attributes: GpuBuffer,
    // Geometry opacity is baked into the BLAS and must be preserved by UPDATE.
    variants: [Option<PoseSet>; 2],
}

impl MeshPoses {
    fn new(d: &Arc<VulkanDevice>, mesh: &MeshAsset) -> Result<Self> {
        let indices = KhrBlasIndices::new(d, &mesh.indices[..mesh.indices.len() / 3 * 3])?;
        let attrs = surface_attributes(&mesh.normals, &mesh.uvs, mesh.positions.len());
        let bytes = bytemuck::cast_slice(&attrs);
        let mut attributes = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrPoseAttributes",
            bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        attributes.write_mapped(0, bytes)?;
        Ok(Self {
            indices,
            attributes,
            variants: Default::default(),
        })
    }

    fn build(
        d: &Arc<VulkanDevice>,
        template: &KhrBlasTemplate,
        topology: u64,
        positions: &[[f32; 3]],
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<KhrBlasEntry> {
        let (blas, build) = KhrBlas::build_dynamic(template, positions)?;
        let header = surface_header(&blas, topology);
        let mut surface_data = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrPoseHeader",
            std::mem::size_of_val(&header) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        surface_data.write_mapped(0, bytemuck::bytes_of(&header))?;
        builds.push(build);
        Ok(KhrBlasEntry { blas, surface_data })
    }
}

#[derive(Default)]
pub(super) struct PosePool {
    meshes: HashMap<AssetId, MeshPoses>,
    submissions: Submissions,
    positions: Vec<[f32; 3]>,
}

impl PosePool {
    pub(super) fn begin(&mut self, slot: usize) {
        self.submissions.acquire(slot);
    }

    /// Reserve all current exact matches before allowing the first new request to refit.
    pub(super) fn mark(&mut self, id: AssetId, opaque: bool, palette: &[Mat4]) -> Option<Blas> {
        self.meshes.get_mut(&id)?.variants[usize::from(opaque)]
            .as_mut()?
            .mark(palette, self.submissions.current)
    }

    pub(super) fn recycle(&mut self) {
        for mesh in self.meshes.values_mut() {
            for set in mesh.variants.iter_mut().flatten() {
                set.recycle(self.submissions.completed);
            }
        }
    }

    pub(super) fn resolve(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        mesh: &MeshAsset,
        opaque: bool,
        palette: &[Mat4],
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Blas> {
        use std::collections::hash_map::Entry;
        let group = match self.meshes.entry(id) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(MeshPoses::new(d, mesh)?),
        };
        let variant = &mut group.variants[usize::from(opaque)];
        let set = match variant {
            Some(set) => set,
            None => variant.insert(PoseSet::new(&group.indices, mesh.positions.len(), opaque)?),
        };
        let last_use = self.submissions.current;
        // Another draw may have filled this cache miss earlier in the same frame.
        if let Some(blas) = set.mark(palette, last_use) {
            return Ok(blas);
        }

        skin_mesh_positions(mesh, palette, &mut self.positions);
        let bytes = bytemuck::cast_slice::<_, u8>(palette);
        let (key, entry) = if let Some((mut key, mut entry)) = set.free.pop() {
            builds.push(entry.blas.refit(&self.positions)?);
            if key.len() == bytes.len() {
                key.copy_from_slice(bytes);
            } else {
                key = bytes.into();
            }
            (key, entry)
        } else {
            (
                bytes.into(),
                MeshPoses::build(
                    d,
                    &set.template,
                    group.attributes.device_address,
                    &self.positions,
                    builds,
                )?,
            )
        };
        let binding = entry.binding();
        set.last_build = last_use;
        set.resident.insert(key, Pose { entry, last_use });
        Ok(binding)
    }

    /// Only completed submissions enter the spare list. Bound idle memory independently
    /// of the frame count, then release empty meshes together with their shared topology.
    pub(super) fn finish(&mut self) {
        self.meshes.retain(|_, mesh| {
            for variant in &mut mesh.variants {
                if let Some(set) = variant {
                    if set.resident.is_empty() {
                        *variant = None;
                    } else {
                        set.free.truncate(set.resident.len() / 16);
                    }
                }
            }
            mesh.variants.iter().any(Option::is_some)
        });
    }

    pub(super) fn retire(
        &mut self,
        dirty: impl Fn(AssetId) -> bool,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        for (_, mesh) in self.meshes.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, mesh);
        }
    }

    pub(super) fn declare(
        &self,
        frame: &mut dyn ResourceAuditFrame,
        site: ResourceSiteDesc,
    ) -> Result<()> {
        for mesh in self.meshes.values() {
            let mut shared = false;
            for set in mesh.variants.iter().flatten() {
                if set.last_build == self.submissions.current {
                    set.template.declare(frame, site)?;
                }
                for pose in set.resident.values() {
                    if pose.last_use != self.submissions.current {
                        continue;
                    }
                    if !shared {
                        mesh.indices.declare(frame, site)?;
                        frame.audit_buffer(mesh.attributes.handle, site, false)?;
                        shared = true;
                    }
                    pose.entry.declare(frame, site)?;
                }
            }
        }
        Ok(())
    }
}
