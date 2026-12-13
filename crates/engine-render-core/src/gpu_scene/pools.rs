//! One asset journal cursor feeds the GeometryPool and SurfacePool systems.
use super::*;
use engine_assets::{MaterialParameters, TextureAsset, TextureSet};

#[derive(Default)]
pub(super) struct AssetChanges {
    revision: u64,
    pub all: bool,
    pub meshes: HashSet<AssetId>,
    pub assemblies: HashSet<AssetId>,
    pub materials: HashSet<AssetId>,
    pub textures: HashSet<AssetId>,
}

impl GpuSceneCache {
    pub(crate) fn poll_asset_changes(&mut self, assets: &AssetRegistry) {
        self.frame_stamp = self.frame_stamp.wrapping_add(1).max(1);
        let delta = &mut self.asset_changes;
        let (revision, updates) = assets.changes_since(delta.revision);
        delta.revision = revision;
        delta.all = updates.is_none();
        delta.materials.clear();
        delta.textures.clear();
        delta.meshes.clear();
        delta.assemblies.clear();
        for change in updates.unwrap_or_default() {
            if change.cast::<MaterialAsset>().is_some()
                || change.cast::<MaterialParameters>().is_some()
                || change.cast::<TextureSet>().is_some()
            {
                delta.materials.insert(change.id);
            } else if change.cast::<TextureAsset>().is_some() {
                delta.textures.insert(change.id);
            } else if change.cast::<NaniteAssemblyAsset>().is_some() {
                delta.assemblies.insert(change.id);
            } else if change.cast::<MeshAsset>().is_some() {
                delta.meshes.insert(change.id);
            }
        }
    }
    pub fn pooled_mesh_count(&self) -> usize {
        self.meshes.len()
    }
    pub(crate) fn refresh_geometry_pool(&mut self, idle_frames: u32) {
        self.retire_assemblies();
        let retire = self.retire_value();
        let epoch = self.frame_stamp;
        let all = self.asset_changes.all;
        let changed = &self.asset_changes.meshes;
        let gap = u64::from(idle_frames.max(MAX_FRAMES_IN_FLIGHT as u32));
        let mut inactive = HashSet::new();
        let mut expired = self
            .meshes
            .iter()
            .filter(|((id, ..), m)| {
                all || changed.contains(id) || epoch.saturating_sub(m.touched) > gap
            })
            .map(|(&key, m)| (m.mesh_idx, key))
            .collect::<Vec<_>>();
        expired.sort_unstable_by_key(|p| std::cmp::Reverse(p.0));
        for (slot, key) in expired {
            let m = self.meshes.remove(&key).unwrap();
            if let Some(dag) = m.dag_asset_id {
                self.geom_streaming
                    .unregister_asset(dag, retire, &self.deletions);
            } else {
                self.deletions.push(retire, m);
            }
            self.free_mesh_indices.push(slot);
            inactive.insert(key.0);
        }
        // Ray templates are shared by all raster variants of a mesh.
        if !inactive.is_empty() {
            for &(id, ..) in self.meshes.keys() {
                inactive.remove(&id);
            }
        }
        inactive.extend(changed);
        self.rays
            .retire_meshes(all, &inactive, retire, &self.deletions);
    }
}
