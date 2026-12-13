//! Shared material slots and typed texture references, owned by the render thread.
//! GPU transfers wait on the previous frame before overwriting tables.
use super::*;
use engine_assets::{MaterialParameters, TextureAsset, TextureSet};
use std::collections::HashSet;

const USAGES: [TextureUsage; 7] = [
    TextureUsage::Color,
    TextureUsage::NormalMap,
    TextureUsage::LinearData,
    TextureUsage::LutPalette,
    TextureUsage::Color,
    TextureUsage::Color,
    TextureUsage::Color,
];
type TextureKey = (AssetId, TextureUsage);
fn bindings(ids: [AssetId; 7]) -> impl Iterator<Item = TextureKey> {
    ids.into_iter().zip(USAGES).filter(|(id, _)| id.is_valid())
}
#[derive(Clone, Copy)]
struct Entry {
    slot: u32,
    textures: [AssetId; 7],
    touched: u64,
    assemblies: u32,
}

#[derive(Default)]
pub(super) struct SurfacePool {
    entries: HashMap<MaterialKey, Entry>,
    references: HashMap<TextureKey, usize>,
    free: Vec<u32>,
    pub(super) epoch: u64,
    revision: u64,
}

impl SurfacePool {
    fn touch(&mut self, key: MaterialKey) -> Option<u32> {
        let entry = self.entries.get_mut(&key)?;
        entry.touched = self.epoch;
        Some(entry.slot)
    }
    fn victim(&self) -> Option<MaterialKey> {
        self.entries
            .iter()
            .filter(|(_, e)| e.assemblies == 0 && e.touched != self.epoch)
            .min_by_key(|(_, e)| (e.touched, e.slot))
            .map(|(&key, _)| key)
    }
    fn insert(&mut self, key: MaterialKey) -> u32 {
        // Slot zero holds the neutral default. All other slots are either used or on the free list.
        let slot = self.free.pop().unwrap_or(self.entries.len() as u32 + 1);
        self.entries.insert(
            key,
            Entry {
                slot,
                touched: self.epoch,
                textures: [AssetId::INVALID; 7],
                assemblies: 0,
            },
        );
        slot
    }
    fn rebind(&mut self, key: MaterialKey, ids: [AssetId; 7], mut release: impl FnMut(TextureKey)) {
        let entry = self.entries.get_mut(&key).unwrap();
        if ids == entry.textures {
            return;
        }
        // Acquire before releasing. Two slots and even two roles in one material may share a VT.
        for binding in bindings(ids) {
            *self.references.entry(binding).or_default() += 1;
        }
        for binding in bindings(std::mem::replace(&mut entry.textures, ids)) {
            let count = self.references.get_mut(&binding).unwrap();
            *count -= 1;
            if *count == 0 {
                self.references.remove(&binding);
                release(binding);
            }
        }
    }
    fn remove(&mut self, key: MaterialKey, release: impl FnMut(TextureKey)) {
        self.rebind(key, [AssetId::INVALID; 7], release);
        let old = self.entries.remove(&key).unwrap();
        debug_assert_eq!(old.assemblies, 0);
        self.free.push(old.slot);
    }
    pub(super) fn pin(&mut self, key: MaterialKey) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.assemblies += 1;
        }
    }
    pub(super) fn unpin(&mut self, key: MaterialKey) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.assemblies -= 1;
        }
    }
}
impl GpuSceneCache {
    fn retire_value(&self) -> u64 {
        self.device
            .graphics_timeline_value
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn pooled_material_count(&self) -> usize {
        self.surfaces.entries.len()
    }
    fn recycle_material(&mut self, key: MaterialKey) {
        let retire = self.retire_value();
        self.surfaces
            .remove(key, |(id, usage)| self.vt.release_asset(id, usage, retire));
    }
    pub(crate) fn refresh_material_pool(&mut self, assets: &AssetRegistry) -> Result<()> {
        self.surfaces.epoch += 1;
        let epoch = self.surfaces.epoch;
        let (revision, updates) = assets.changes_since(self.surfaces.revision);
        let mut materials = HashSet::new();
        let mut textures = HashSet::new();
        let mut assemblies = HashSet::new();
        let mut meshes = HashSet::new();
        if let Some(updates) = &updates {
            for change in updates {
                if change.cast::<MaterialAsset>().is_some()
                    || change.cast::<MaterialParameters>().is_some()
                    || change.cast::<TextureSet>().is_some()
                {
                    materials.insert(change.id);
                } else if change.cast::<TextureAsset>().is_some() {
                    textures.insert(change.id);
                } else if change.cast::<NaniteAssemblyAsset>().is_some() {
                    assemblies.insert(change.id);
                } else if change.cast::<MeshAsset>().is_some() {
                    meshes.insert(change.id);
                }
            }
        }
        self.retire_assemblies(epoch, updates.is_none(), &assemblies, &meshes);
        // Keep a short warm cache for transient visibility and cell changes.
        let expired = self
            .surfaces
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.assemblies == 0 && entry.touched + (MAX_FRAMES_IN_FLIGHT as u64) < epoch)
                    .then_some(key)
            })
            .collect::<Vec<_>>();
        for key in expired {
            self.recycle_material(key);
        }
        if updates.is_none() || !materials.is_empty() || !textures.is_empty() {
            let retire = self.retire_value();
            for &(id, usage) in self.surfaces.references.keys() {
                if updates.is_none() || textures.contains(&id) {
                    self.vt.release_asset(id, usage, retire);
                }
            }
            let mut dirty = self
                .surfaces
                .entries
                .iter()
                .filter_map(|(&k, e)| {
                    (updates.is_none()
                        || [k.base, k.parameters, k.textures]
                            .iter()
                            .any(|id| materials.contains(id))
                        || e.textures.iter().any(|id| textures.contains(id)))
                    .then_some((e.slot, k))
                })
                .collect::<Vec<_>>();
            dirty.sort_unstable_by_key(|p| p.0);
            for (slot, key) in dirty {
                self.upload_material(key, assets, slot)?;
            }
        }
        self.surfaces.revision = revision;
        Ok(())
    }
    pub(super) fn ensure_material_slot(
        &mut self,
        key: MaterialKey,
        assets: &AssetRegistry,
    ) -> Result<u32> {
        if !key.base.is_valid() {
            return Ok(0);
        }
        if let Some(slot) = self.surfaces.touch(key) {
            return Ok(slot);
        }
        if self.surfaces.entries.len() + 1 >= Self::MAX_MATERIALS {
            let victim = self.surfaces.victim().ok_or_else(|| {
                anyhow::anyhow!(
                    "material table exhausted, {} simultaneous bindings",
                    Self::MAX_MATERIALS - 1
                )
            })?;
            self.recycle_material(victim);
        }
        let slot = self.surfaces.insert(key);
        self.upload_material(key, assets, slot)?;
        Ok(slot)
    }
    fn upload_material(
        &mut self,
        key: MaterialKey,
        assets: &AssetRegistry,
        slot: u32,
    ) -> Result<()> {
        // A late material gets a stable slot too, including when referenced by a cached assembly.
        let m = key.resolve(assets).unwrap_or_default();
        let ids = m.texture_ids();
        let retire = self.retire_value();
        self.surfaces.rebind(key, ids, |(id, usage)| {
            self.vt.release_asset(id, usage, retire)
        });
        let mut textures = [u32::MAX; 7];
        for ((out, id), usage) in textures.iter_mut().zip(ids).zip(USAGES) {
            if id.is_valid() {
                *out = self.vt.resolve_or_upload(id, assets, usage)?;
            }
        }
        let [albedo, normal, orm, lut, a, b, c] = textures;
        let encoded = encode_material_gpu(&m, albedo, lut, normal, orm, a, b, c);
        self.pending_mat_uploads.insert(slot, encoded);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_bindings_release_by_usage_and_pin_assembly_slots() {
        let mut pool = SurfacePool::default();
        let a = MaterialKey::new(AssetId::from_path("a"));
        let b = MaterialKey::new(AssetId::from_path("b"));
        let tex = AssetId::from_path("tex");
        let mut released = Vec::new();
        let slot = pool.insert(a);
        let mut ids = [AssetId::INVALID; 7];
        ids[0] = tex;
        ids[4] = tex;
        ids[1] = tex;
        pool.rebind(a, ids, |k| released.push(k));
        pool.insert(b);
        ids[1] = AssetId::INVALID;
        pool.rebind(b, ids, |k| released.push(k));
        pool.pin(b);
        assert!(pool.victim().is_none());
        pool.epoch += 1;
        assert_eq!(pool.victim(), Some(a));
        pool.remove(a, |k| released.push(k));
        assert_eq!(released, [(tex, TextureUsage::NormalMap)]);
        assert!(pool.victim().is_none());
        assert_eq!(pool.insert(a), slot);
        pool.unpin(b);
        assert_eq!(pool.victim(), Some(b));
        pool.remove(b, |k| released.push(k));
        assert_eq!(released[1], (tex, TextureUsage::Color));
        assert!(pool.references.is_empty());
    }
}
