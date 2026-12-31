//! Shared material slots and typed texture references, owned by the render thread.
//! GPU transfers wait on the previous frame before overwriting tables.
use super::*;

type TextureKey = (AssetId, TextureUsage);
const EMPTY: [TextureKey; 8] = [(AssetId::INVALID, TextureUsage::Color); 8];
fn active(keys: [TextureKey; 8]) -> impl Iterator<Item = TextureKey> {
    keys.into_iter().filter(|(id, _)| id.is_valid())
}
#[derive(Clone, Copy)]
struct Entry {
    slot: u32,
    interpreted: bool,
    cutout_interpreted: bool,
    transmissive: bool,
    tessellated: bool,
    clearcoat: bool,
    assemblies: u32,
}

/// Cached static blocks and material keys share this slot metadata. The revision
/// is the one assigned to the GPU material, independent of view history resets.
#[derive(Clone, Copy, Default)]
struct MaterialSlot {
    touched: u64,
    revision: u32,
    double_sided: bool,
    cutout: bool,
    rvt_writer: bool,
}

#[derive(Default)]
pub(crate) struct SurfacePool {
    entries: HashMap<MaterialKey, Entry>,
    slots: Vec<MaterialSlot>,
    slot_textures: Vec<[TextureKey; 8]>,
    references: HashMap<TextureKey, usize>,
    // Asset changes are consumed once. Keep unfinished uploads until a successful retry or eviction.
    pending_reloads: BTreeMap<u32, MaterialKey>,
    free: Vec<u32>,
    pub(super) epoch: u64,
    revision: u32,
    /// Bumped ONLY when an authored material or texture asset actually changes (hot-reload).
    /// Drives `ViewHistory` and `GpuCamera.surface_epoch` (`worldStamp`).
    pub(crate) edits: u32,
    /// Bumped whenever a material slot is recycled/reassigned OR an authored material changes.
    /// Invalidates shared batches and rechecks static ray bindings without resetting view histories.
    pub(crate) pool_edits: u32,
}

impl SurfacePool {
    #[inline]
    pub(super) fn is_double_sided(&self, slot: u32) -> bool {
        self.slots
            .get(slot as usize)
            .is_some_and(|s| s.double_sided)
    }

    #[inline]
    pub(super) fn is_cutout(&self, slot: u32) -> bool {
        self.slots.get(slot as usize).is_some_and(|s| s.cutout)
    }

    #[inline]
    pub(super) fn is_rvt_writer(&self, slot: u32) -> bool {
        self.slots.get(slot as usize).is_some_and(|s| s.rvt_writer)
    }

    #[inline]
    pub(super) fn binding_revision(&self, slot: u32) -> u32 {
        self.slots.get(slot as usize).map_or(0, |s| s.revision)
    }

    #[inline]
    pub(super) fn touch_slot(&mut self, slot: u32) {
        if slot != 0 {
            self.slots[slot as usize].touched = self.epoch;
        }
    }

    fn set_slot_flags(
        &mut self,
        slot: u32,
        double_sided: bool,
        cutout: bool,
        rvt_writer: bool,
    ) -> u32 {
        self.revision = self.revision.wrapping_add(1).max(1);
        let state = &mut self.slots[slot as usize];
        state.revision = self.revision;
        state.double_sided = double_sided;
        state.cutout = cutout;
        state.rvt_writer = rvt_writer;
        self.revision
    }

    #[inline]
    fn last_touched(&self, entry: &Entry) -> u64 {
        self.slots[entry.slot as usize].touched
    }

    pub(crate) fn slot(&self, key: MaterialKey) -> crate::ray_scene::RayMaterial {
        self.entries
            .get(&key)
            .map_or_else(Default::default, |e| crate::ray_scene::RayMaterial {
                slot: e.slot,
                cutout: self.is_cutout(e.slot),
                interpreted: e.interpreted,
                cutout_interpreted: e.cutout_interpreted,
            })
    }
    fn touch(&mut self, key: MaterialKey) -> Option<u32> {
        let slot = self.entries.get(&key)?.slot;
        self.touch_slot(slot);
        Some(slot)
    }
    fn victim(&self) -> Option<MaterialKey> {
        self.entries
            .iter()
            .filter(|(_, e)| e.assemblies == 0 && self.last_touched(e) != self.epoch)
            .min_by_key(|(_, e)| (self.last_touched(e), e.slot))
            .map(|(&key, _)| key)
    }
    fn insert(&mut self, key: MaterialKey) -> u32 {
        // Slot zero holds the neutral default. All other slots are either used or on the free list.
        let slot = self.free.pop().unwrap_or(self.entries.len() as u32 + 1);
        if slot as usize >= self.slots.len() {
            self.slots
                .resize(slot as usize + 1, MaterialSlot::default());
            self.slot_textures.resize(self.slots.len(), EMPTY);
        }
        self.touch_slot(slot);
        self.entries.insert(
            key,
            Entry {
                slot,
                interpreted: false,
                cutout_interpreted: false,
                transmissive: false,
                tessellated: false,
                clearcoat: false,
                assemblies: 0,
            },
        );
        slot
    }
    fn rebind(
        &mut self,
        key: MaterialKey,
        ids: [TextureKey; 8],
        mut release: impl FnMut(TextureKey),
    ) {
        let bindings = &mut self.slot_textures[self.entries[&key].slot as usize];
        if ids == *bindings {
            return;
        }
        // Acquire before releasing. Two slots and even two roles in one material may share a VT.
        for binding in active(ids) {
            *self.references.entry(binding).or_default() += 1;
        }
        for binding in active(std::mem::replace(bindings, ids)) {
            let count = self.references.get_mut(&binding).unwrap();
            *count -= 1;
            if *count == 0 {
                self.references.remove(&binding);
                release(binding);
            }
        }
    }
    fn remove(&mut self, key: MaterialKey, release: impl FnMut(TextureKey)) {
        self.rebind(key, EMPTY, release);
        let old = self.entries.remove(&key).unwrap();
        debug_assert_eq!(old.assemblies, 0);
        self.pending_reloads.remove(&old.slot);
        // Slot reuse invalidates binding caches without flushing view histories.
        self.pool_edits = self.pool_edits.wrapping_add(1);
        self.slots[old.slot as usize] = MaterialSlot::default();
        self.free.push(old.slot);
    }
    fn resolve_textures(
        &mut self,
        key: MaterialKey,
        ids: [TextureKey; 8],
        vt: &mut VirtualTextureSystem,
        assets: &AssetRegistry,
        retire: u64,
    ) -> Result<[u32; 8]> {
        let textures = vt.resolve_bindings(ids, assets)?;
        self.rebind(key, ids, |(id, usage)| vt.release_asset(id, usage, retire));
        Ok(textures)
    }
    #[inline]
    pub(super) fn textures_for_slot(&self, slot: u32) -> Option<&[TextureKey; 8]> {
        self.slot_textures.get(slot as usize)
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

    fn any_active(&self, matches: impl Fn(&Entry) -> bool) -> bool {
        self.entries.values().any(|entry| {
            matches(entry) && (entry.assemblies != 0 || self.last_touched(entry) == self.epoch)
        })
    }

    pub(crate) fn has_tessellation(&self) -> bool {
        self.any_active(|entry| entry.tessellated)
    }
}
impl GpuSceneCache {
    pub fn pooled_material_count(&self) -> usize {
        self.world.surfaces.entries.len()
    }
    /// Ignore unreferenced materials kept warm for a few frames.
    pub fn has_transmission(&self) -> bool {
        self.world.surfaces.any_active(|entry| entry.transmissive)
    }
    pub fn has_interpreted_cutout(&self) -> bool {
        self.world
            .surfaces
            .any_active(|entry| entry.cutout_interpreted)
    }
    pub fn has_clearcoat(&self) -> bool {
        self.world.surfaces.any_active(|entry| entry.clearcoat)
    }
    fn recycle_material(&mut self, key: MaterialKey) {
        self.release_program(key);
        let retire = self.shared.device.reserved_graphics_timeline();
        self.world
            .pending_mat_uploads
            .remove(&self.world.surfaces.entries[&key].slot);
        let vt = &mut self.world.vt;
        self.world
            .surfaces
            .remove(key, |(id, usage)| vt.release_asset(id, usage, retire));
    }
    pub(crate) fn refresh_material_pool(&mut self, assets: &AssetRegistry) -> Result<()> {
        let epoch = self.world.frame_stamp;
        self.world.surfaces.epoch = epoch;
        // Keep a short warm cache for transient visibility and cell changes.
        let expired = self
            .world
            .surfaces
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.assemblies == 0
                    && self.world.surfaces.last_touched(entry) + (MAX_FRAMES_IN_FLIGHT as u64)
                        < epoch)
                    .then_some(key)
            })
            .collect::<Vec<_>>();
        for key in expired {
            self.recycle_material(key);
        }
        let all_materials = self.world.asset_changes.all_materials;
        let all_textures = self.world.asset_changes.all_textures;
        if all_materials
            || all_textures
            || !self.world.asset_changes.materials.is_empty()
            || !self.world.asset_changes.textures.is_empty()
        {
            let retire = self.shared.device.reserved_graphics_timeline();
            for &(id, usage) in self.world.surfaces.references.keys() {
                if all_textures || self.world.asset_changes.textures.contains(&id) {
                    self.world.vt.release_asset(id, usage, retire);
                }
            }
            let materials = &self.world.asset_changes.materials;
            let textures = &self.world.asset_changes.textures;
            let pool = &mut self.world.surfaces;
            let mut changed = false;
            for (&key, entry) in &pool.entries {
                if all_materials
                    || all_textures
                    || [key.base, key.parameters, key.textures]
                        .iter()
                        .any(|id| materials.contains(id))
                    || pool.slot_textures[entry.slot as usize]
                        .iter()
                        .any(|(id, _)| textures.contains(id))
                {
                    pool.pending_reloads.insert(entry.slot, key);
                    changed = true;
                }
            }
            if changed {
                pool.edits = pool.edits.wrapping_add(1);
                pool.pool_edits = pool.pool_edits.wrapping_add(1);
            }
        }
        while let Some((&slot, &key)) = self.world.surfaces.pending_reloads.first_key_value() {
            self.upload_material(key, assets, slot)?;
            self.world.surfaces.pending_reloads.pop_first();
        }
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
        if let Some(slot) = self.world.surfaces.touch(key) {
            return Ok(slot);
        }
        if self.world.surfaces.entries.len() + 1 >= Self::MAX_MATERIALS {
            let victim = self.world.surfaces.victim().ok_or_else(|| {
                anyhow::anyhow!(
                    "material table exhausted, {} simultaneous bindings",
                    Self::MAX_MATERIALS - 1
                )
            })?;
            self.recycle_material(victim);
        }
        let slot = self.world.surfaces.insert(key);
        self.upload_material(key, assets, slot)
            .inspect_err(|_| self.recycle_material(key))?;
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
        m.layers.validate()?;
        anyhow::ensure!(
            m.parameter.iter().all(|v| v.is_finite()),
            "non-finite graph parameter"
        );
        let scale = m
            .program
            .as_ref()
            .and_then(|p| p.base_multiplier(m.parameter));
        let program = self.bind_program(key, m.program.as_ref().filter(|_| scale.is_none()))?;
        let ids: [TextureKey; 8] = m
            .texture_slots()
            .map(|(h, usage)| (h.map_or(AssetId::INVALID, |v| v.id), usage));
        let retire = self.shared.device.reserved_graphics_timeline();
        let textures =
            self.world
                .surfaces
                .resolve_textures(key, ids, &mut self.world.vt, assets, retire)?;
        let [
            albedo,
            normal,
            orm,
            uv_lut,
            detail_a,
            detail_b,
            detail_c,
            displacement,
        ] = textures;
        let mut encoded = encode_material_gpu(
            &m,
            MaterialTextureSlots {
                albedo,
                uv_lut,
                normal,
                orm,
                detail_a,
                detail_b,
                detail_c,
                displacement,
            },
        );
        let tag = engine_assets::BakeSurface::new(&m, assets).voxel_tag();
        encoded.displacement[2] = (tag & 0xffff) as f32;
        encoded.displacement[3] = (tag >> 16) as f32;
        encoded.program = program;
        if let Some(factor) = scale {
            encoded.extra_slots[3] |= engine_assets::MaterialFlags::BASE_SCALE.0;
            encoded.parameter = factor;
        }
        let double_sided =
            (encoded.extra_slots[3] & engine_assets::MaterialFlags::DOUBLE_SIDED.0) != 0;
        let is_cutout = m.alpha_cutoff > 0.;
        let is_rvt_writer =
            (encoded.extra_slots[3] & engine_assets::MaterialFlags::RVT_WRITER.0) != 0;
        encoded.revision =
            self.world
                .surfaces
                .set_slot_flags(slot, double_sided, is_cutout, is_rvt_writer);
        let entry = self.world.surfaces.entries.get_mut(&key).unwrap();
        entry.interpreted = encoded.program != 0;
        entry.cutout_interpreted = encoded.program != 0
            && m.program
                .as_ref()
                .is_some_and(|p| p.visibility_offset() != 0);
        entry.clearcoat = encoded.coat[0] > 0.0;
        entry.transmissive = m.shading == engine_assets::ShadingModel::PBR
            && m.layers.transmission > 0.
            && m.layers.subsurface == 0.;
        entry.tessellated = (encoded.extra_slots[3]
            & (engine_assets::MaterialFlags::TESSELLATE_DISPLACE.0
                | engine_assets::MaterialFlags::TESSELLATE_PN.0))
            != 0;
        self.world.pending_mat_uploads.insert(slot, encoded);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_assets::TextureAsset;
    impl GpuSceneCache {
        pub(crate) fn verify_material_texture_retry(
            vt: &mut VirtualTextureSystem,
            assets: &AssetRegistry,
        ) -> Result<()> {
            let mut surfaces = SurfacePool::default();
            let key = MaterialKey::new(AssetId::from_path("vt/material"));
            let slot = surfaces.insert(key);
            let image = |name: &str, len| {
                assets
                    .insert_named(name, TextureAsset::new(name, 1, 1, false, vec![128; len]))
                    .id
            };
            let mut old = EMPTY;
            old[0].0 = image("vt/retained", 4);
            let original = surfaces.resolve_textures(key, old, vt, assets, 1)?;
            let mut replacement = EMPTY;
            replacement[0].0 = image("vt/fresh", 4);
            replacement[1] = (image("vt/invalid", 3), TextureUsage::NormalMap);
            let err = surfaces
                .resolve_textures(key, replacement, vt, assets, 2)
                .unwrap_err();
            assert!(err.to_string().contains("RGBA8"), "{err:#}");
            assert_eq!(
                surfaces.textures_for_slot(slot),
                Some(&old),
                "failed material replaced live references"
            );
            assert_eq!(surfaces.references, HashMap::from([(old[0], 1)]));
            assert_eq!(vt.len(), 1);
            assert_eq!(
                vt.resolve_or_upload(old[0].0, assets, old[0].1)?,
                original[0]
            );
            replacement[1].0 = image("vt/repaired", 4);
            surfaces.resolve_textures(key, replacement, vt, assets, 3)?;
            assert_eq!(surfaces.textures_for_slot(slot), Some(&replacement));
            assert_eq!(vt.len(), 2);
            surfaces.remove(key, |(id, usage)| vt.release_asset(id, usage, 4));
            assert!(vt.is_empty());
            Ok(())
        }
    }

    fn bindings(ids: [AssetId; 8], albedo: TextureUsage) -> [TextureKey; 8] {
        use TextureUsage::*;
        let roles = [
            albedo, NormalMap, LinearData, LutPalette, Color, Color, Color, LinearData,
        ];
        std::array::from_fn(|i| (ids[i], roles[i]))
    }
    #[test]
    fn recycled_material_invalidates_old_static_binding_without_resetting_view_history() {
        let mut pool = SurfacePool::default();
        let old = MaterialKey::new(AssetId::from_path("cached/static"));
        let new = MaterialKey::new(AssetId::from_path("incoming/dynamic"));
        let slot = pool.insert(old);
        pool.set_slot_flags(slot, false, false, false);
        let cached = blocks::CachedResolve {
            mesh_edits: 7,
            material_revision: pool.binding_revision(slot),
            mesh: MeshL1Entry::default().info,
            material: slot,
            two_sided: false,
            has_discard: false,
        };
        let history = pool.edits;
        assert!(cached.valid_for(7, &pool));
        assert!(!cached.valid_for(8, &pool));
        let other = MaterialKey::new(AssetId::from_path("unrelated"));
        let unrelated = pool.insert(other);
        pool.set_slot_flags(unrelated, false, false, true);
        pool.remove(other, |_| unreachable!());
        assert!(cached.valid_for(7, &pool));
        pool.epoch += 1;
        assert_eq!(pool.victim(), Some(old));
        pool.remove(old, |_| unreachable!());
        assert_eq!(pool.insert(new), slot);
        pool.set_slot_flags(slot, true, true, false);
        assert!(pool.is_double_sided(slot) && pool.is_cutout(slot));
        assert!(pool.slot(new).cutout);
        assert_eq!(pool.edits, history);
        assert!(!cached.valid_for(7, &pool));
    }

    #[test]
    fn shared_bindings_release_by_usage_and_pin_assembly_slots() {
        let mut pool = SurfacePool::default();
        let a = MaterialKey::new(AssetId::from_path("a"));
        let b = MaterialKey::new(AssetId::from_path("b"));
        let tex = AssetId::from_path("tex");
        let mut released = Vec::new();
        let slot = pool.insert(a);
        let mut ids = [AssetId::INVALID; 8];
        ids[0] = tex;
        ids[4] = tex;
        ids[1] = tex;
        pool.rebind(a, bindings(ids, TextureUsage::Color), |k| released.push(k));
        pool.insert(b);
        ids[1] = AssetId::INVALID;
        pool.rebind(b, bindings(ids, TextureUsage::Color), |k| released.push(k));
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

    #[test]
    fn changing_a_cutoff_releases_only_that_mask_family() {
        let mut pool = SurfacePool::default();
        let key = MaterialKey::new(AssetId::from_path("masked"));
        pool.insert(key);
        let tex = AssetId::from_path("leaves");
        let mut ids = [AssetId::INVALID; 8];
        ids[0] = tex;
        ids[4] = tex;
        let mut dropped = Vec::new();
        for threshold in [128, 128, 96] {
            pool.rebind(key, bindings(ids, TextureUsage::Cutout(threshold)), |k| {
                dropped.push(k)
            });
        }
        assert_eq!(dropped, [(tex, TextureUsage::Cutout(128))]);
        assert_eq!(pool.references.len(), 2);
        pool.remove(key, |k| dropped.push(k));
        assert!(pool.references.is_empty());
    }
}
