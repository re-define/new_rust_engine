//! Isolated per-type asset journal cursors feed `GeometryPool`, `SurfacePool`, and assemblies
//! so bulk-loading one asset type (e.g. textures) never overflows or evicts another type's cache.
use super::*;
use engine_assets::{AssetCursor, MaterialParameters, TextureAsset, TextureSet};

#[derive(Default)]
pub(super) struct AssetChanges {
    mesh_cursor: AssetCursor,
    assembly_cursor: AssetCursor,
    material_cursor: AssetCursor,
    params_cursor: AssetCursor,
    texset_cursor: AssetCursor,
    texture_cursor: AssetCursor,
    pub all_meshes: bool,
    pub all_assemblies: bool,
    pub all_materials: bool,
    pub all_textures: bool,
    pub meshes: HashSet<AssetId>,
    pub assemblies: HashSet<AssetId>,
    pub materials: HashSet<AssetId>,
    pub textures: HashSet<AssetId>,
}

impl GpuSceneCache {
    pub(crate) fn poll_asset_changes(&mut self, assets: &AssetRegistry) {
        self.world.frame_stamp = self.world.frame_stamp.wrapping_add(1).max(1);
        let delta = &mut self.world.asset_changes;
        delta.meshes.clear();
        delta.assemblies.clear();
        delta.materials.clear();
        delta.textures.clear();

        let d_mesh = assets.poll_changes_of::<MeshAsset>(&mut delta.mesh_cursor);
        delta.all_meshes = d_mesh.is_overflowed();
        if let Some(ids) = d_mesh.as_slice() {
            delta.meshes.extend(ids.iter().copied());
        }

        let d_asm = assets.poll_changes_of::<NaniteAssemblyAsset>(&mut delta.assembly_cursor);
        delta.all_assemblies = d_asm.is_overflowed();
        if let Some(ids) = d_asm.as_slice() {
            delta.assemblies.extend(ids.iter().copied());
        }

        let d_mat = assets.poll_changes_of::<MaterialAsset>(&mut delta.material_cursor);
        let d_params = assets.poll_changes_of::<MaterialParameters>(&mut delta.params_cursor);
        let d_tset = assets.poll_changes_of::<TextureSet>(&mut delta.texset_cursor);
        delta.all_materials =
            d_mat.is_overflowed() || d_params.is_overflowed() || d_tset.is_overflowed();
        for ids in [d_mat.as_slice(), d_params.as_slice(), d_tset.as_slice()]
            .into_iter()
            .flatten()
        {
            delta.materials.extend(ids.iter().copied());
        }

        let d_tex = assets.poll_changes_of::<TextureAsset>(&mut delta.texture_cursor);
        delta.all_textures = d_tex.is_overflowed();
        if let Some(ids) = d_tex.as_slice() {
            delta.textures.extend(ids.iter().copied());
        }
    }

    pub fn pooled_mesh_count(&self) -> usize {
        self.world.meshes.len()
    }

    pub(crate) fn refresh_geometry_pool(&mut self, idle_frames: u32) {
        self.retire_assemblies();
        // Sync O(1) dense per-slot touches written by the cached static page fast path.
        for m in self.world.meshes.values_mut() {
            if let Some(&t) = self.world.mesh_slot_touched.get(m.mesh_idx as usize) {
                m.touched = m.touched.max(t);
            }
        }
        let retire = self.retire_value();
        let epoch = self.world.frame_stamp;
        let all = self.world.asset_changes.all_meshes;
        let changed = &self.world.asset_changes.meshes;
        let gap = u64::from(idle_frames.max(MAX_FRAMES_IN_FLIGHT as u32));
        let mut expired = self
            .world
            .meshes
            .iter()
            .filter(|((id, ..), m)| {
                all || changed.contains(id) || epoch.saturating_sub(m.touched) > gap
            })
            .map(|(&key, m)| (m.mesh_idx, key))
            .collect::<Vec<_>>();
        if !expired.is_empty() {
            self.world.mesh_edits = self.world.mesh_edits.wrapping_add(1);
        }
        expired.sort_unstable_by_key(|p| std::cmp::Reverse(p.0));
        for (slot, key) in expired {
            let m = self.world.meshes.remove(&key).unwrap();
            if let Some(dag) = m.dag_asset_id {
                if self.world.asset_dag_id.get(&key.0) == Some(&dag) {
                    self.world.asset_dag_id.remove(&key.0);
                }
                self.world
                    .geom_streaming
                    .unregister_asset(dag, retire, &self.shared.deletions);
                self.world
                    .rays
                    .unregister_dag_asset(dag, retire, &self.shared.deletions);
            } else {
                self.shared.deletions.push(retire, m);
            }
            if let Some(entry) = self.world.mesh_index_info.get_mut(slot as usize) {
                *entry = None;
            }
            if let Some(entry) = self.world.mesh_dag_handles.get_mut(slot as usize) {
                *entry = None;
            }
            self.world.free_mesh_indices.push(slot);
        }
        // A template can still shadow an aggregate even after the original
        // raster mesh expires. Share asset invalidation, keep independent ages.
        self.world
            .rays
            .retire_meshes(all, changed, gap, retire, &self.shared.deletions);
    }
}
