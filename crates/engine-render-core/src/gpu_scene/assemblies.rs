//! Per-assembly placements point into the same surface and mesh tables as single instances.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct AssemblySlice {
    pub offset: u32,
    pub count: u32,
    pub depth: u32,
    pub triangles: u64,
    pub revision: u32,
}
pub(super) struct AssemblyEntry {
    slice: AssemblySlice,
    materials: Vec<MaterialKey>,
    meshes: Vec<AssetId>,
    pub(super) touched: u64,
}
impl GpuSceneCache {
    pub(super) fn retire_assemblies(&mut self) {
        let epoch = self.world.frame_stamp;
        let changes = &self.world.asset_changes;
        let dag = self.shared.device.supports_mesh_shader;
        let surfaces = &mut self.world.surfaces;
        let ranges = &mut self.world.assembly_ranges;
        let meshes = &mut self.world.meshes;
        let before = self.world.asset_to_assembly_slice.len();
        self.world.asset_to_assembly_slice.retain(|id, entry| {
            if changes.all_assemblies
                || changes.all_meshes
                || entry.touched + (MAX_FRAMES_IN_FLIGHT as u64) < epoch
                || changes.assemblies.contains(id)
                || (!changes.meshes.is_empty()
                    && entry.meshes.iter().any(|m| changes.meshes.contains(m)))
            {
                for &key in &entry.materials {
                    surfaces.unpin(key);
                }
                ranges.release(entry.slice.offset, entry.slice.count);
                false
            } else {
                for &mesh in &entry.meshes {
                    if let Some(m) = meshes.get_mut(&(mesh, dag, dag)) {
                        m.touched = epoch;
                    }
                }
                true
            }
        });
        if self.world.asset_to_assembly_slice.len() != before {
            self.world.assembly_edits = self.world.assembly_edits.wrapping_add(1);
        }
    }

    pub fn assembly_parts_used(&self) -> u32 {
        self.world.assembly_ranges.used()
    }

    /// Upload a `NaniteAssemblyAsset` ONCE into the persistent `GpuOnly` `AssemblyTransforms` SSBO!
    /// All instances of the same assembly share the exact same `(offset, count)` slice on GPU
    /// (zero CPU flattening, zero duplicated part transforms or DAGs!).
    pub(super) fn ensure_assembly_uploaded(
        &mut self,
        asm_id: AssetId,
        assets: &AssetRegistry,
    ) -> Result<Option<AssemblySlice>> {
        let epoch = self.world.frame_stamp;
        if let Some(cached) = self.world.asset_to_assembly_slice.get_mut(&asm_id) {
            cached.touched = epoch;
            return Ok(Some(cached.slice));
        }
        let Some(asm) = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id)) else {
            return Ok(None);
        };
        if asm.placements.is_empty() {
            return Ok(None);
        }

        // Resolve every unique part mesh & material ONCE!
        struct ResolvedPart {
            mesh_idx: u32,
            mat_idx: u32,
            bounds_sphere: [f32; 4],
            bvh_depth: u32,
            tri_count: u64,
        }
        let mut resolved_parts: Vec<Option<ResolvedPart>> = Vec::with_capacity(asm.parts.len());
        for part in &asm.parts {
            let Some(mesh) = self.ensure_mesh_uploaded(part.mesh.id, Default::default(), assets)?
            else {
                resolved_parts.push(None);
                continue;
            };
            if mesh.dag.is_none() {
                resolved_parts.push(None);
                continue;
            }
            let mat_idx = self.ensure_material_slot(MaterialKey::new(part.material.id), assets)?;
            let bounds_sphere = assets
                .get(part.mesh)
                .map(|m| {
                    [
                        m.bounds_center[0],
                        m.bounds_center[1],
                        m.bounds_center[2],
                        m.bounds_radius,
                    ]
                })
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            resolved_parts.push(Some(ResolvedPart {
                mesh_idx: mesh.mesh_idx,
                mat_idx,
                bounds_sphere,
                bvh_depth: mesh.bvh_depth,
                tri_count: (mesh.index_count as u64) / 3,
            }));
        }

        let valid_parts = asm
            .placements
            .iter()
            .filter(|pl| {
                resolved_parts
                    .get(pl.part_index as usize)
                    .is_some_and(Option::is_some)
            })
            .count();
        if valid_parts == 0 {
            return Ok(None);
        }
        let offset = self
            .world
            .assembly_ranges
            .reserve(valid_parts.try_into()?)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "assembly table needs {valid_parts} contiguous slots, {} of {} in use",
                    self.world.assembly_ranges.used(),
                    Self::MAX_ASSEMBLY_PARTS
                )
            })?;
        let mut count = 0u32;
        let mut max_depth = 1u32;
        let mut eff_tris = 0u64;
        for pl in &asm.placements {
            let Some(Some(rp)) = resolved_parts.get(pl.part_index as usize) else {
                continue;
            };
            let rows = mat4_to_rows3(pl.local_transform);
            let gpu_part = GpuAssemblyPart {
                local_row0: rows[0],
                local_row1: rows[1],
                local_row2: rows[2],
                part_mesh_idx: rp.mesh_idx,
                part_material_idx: rp.mat_idx,
                parent_bone_idx: pl.bone_index,
                tint_packed: pack_unorm8x4(pl.tint),
                part_bounds_sphere: rp.bounds_sphere,
            };
            self.world
                .pending_assembly_uploads
                .insert(offset + count, gpu_part);
            count += 1;
            max_depth = max_depth.max(rp.bvh_depth);
            eff_tris += rp.tri_count;
        }
        let entry = AssemblySlice {
            offset,
            count,
            depth: max_depth,
            triangles: eff_tris,
            revision: self.next_geometry_revision(),
        };
        let materials = asm
            .parts
            .iter()
            .zip(resolved_parts)
            .filter_map(|(part, info)| {
                info.filter(|p| p.mat_idx != 0)
                    .map(|_| MaterialKey::new(part.material.id))
            })
            .collect::<Vec<_>>();
        for &key in &materials {
            self.world.surfaces.pin(key);
        }
        self.world.asset_to_assembly_slice.insert(
            asm_id,
            AssemblyEntry {
                slice: entry,
                materials,
                meshes: asm.parts.iter().map(|p| p.mesh.id).collect(),
                touched: epoch,
            },
        );
        self.world.assembly_edits = self.world.assembly_edits.wrapping_add(1);
        Ok(Some(entry))
    }
}
