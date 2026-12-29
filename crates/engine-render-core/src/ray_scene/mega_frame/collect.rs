//! MegaGeometry per-frame instance, assembly, skinned actor, and near-field wind collector.

use super::{CollectedMegaFrame, SkinnedDraw};
use crate::ray_scene::dag_blas::DagBlasPool;
use crate::ray_scene::deformed_mega::{SKIN_MAX_DIST_M, SKIN_NEAR_DIST_M, WindRequests};
use crate::ray_scene::surfaces::{Blas, Surface};
use crate::ray_scene::{RayMaterial, RayScene, is_valid_affine, static_emit};
use crate::{RenderSnapshot, snapshot::pack_unorm8x4};
use engine_assets::{AssetRegistry, GeometryMode, MaterialKey, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

pub(super) struct CollectMegaInput<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub assets: &'a AssetRegistry,
    pub origin: glam::DVec3,
    pub cam_in_origin: glam::Vec3,
    pub prep_epoch: u64,
    pub use_wind: bool,
    pub asset_dag_id: &'a HashMap<AssetId, u32>,
    pub materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
}

struct TouchState<'a> {
    prep_epoch: u64,
    epoch: u64,
    asset_dag_id: &'a HashMap<AssetId, u32>,
    touch_l1: &'a mut [(u64, AssetId)],
    touched: &'a mut HashMap<AssetId, u64>,
    bottom: &'a mut HashMap<AssetId, Blas>,
    missing_khr: &'a mut BTreeSet<AssetId>,
    active_aids: &'a mut Vec<u32>,
    active_aids_seen: &'a mut HashSet<u32>,
}

impl TouchState<'_> {
    #[inline]
    fn touch(&mut self, id: AssetId) {
        let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
        let entry = self.touch_l1[idx];
        if entry.0 != self.prep_epoch || entry.1 != id {
            self.touch_l1[idx] = (self.prep_epoch, id);
            self.touched.insert(id, self.epoch);
            if let Some(&aid) = self.asset_dag_id.get(&id) {
                if self.active_aids_seen.insert(aid) {
                    self.active_aids.push(aid);
                }
                self.bottom.insert(
                    id,
                    Blas {
                        address: DagBlasPool::encode_indirect_blas(aid),
                        data: 0,
                    },
                );
            } else if !self.bottom.contains_key(&id) {
                self.missing_khr.insert(id);
            }
        }
    }
}

impl RayScene {
    pub(super) fn collect_mega_instances(
        &mut self,
        input: CollectMegaInput<'_>,
    ) -> CollectedMegaFrame {
        let CollectMegaInput {
            snapshot,
            assets,
            origin,
            cam_in_origin,
            prep_epoch,
            use_wind,
            asset_dag_id,
            materials,
        } = input;
        let mut missing_khr: BTreeSet<AssetId> = BTreeSet::new();
        let mut active_aids: Vec<u32> = Vec::new();
        let mut active_aids_seen: HashSet<u32> = HashSet::new();
        let mut wind_requests = WindRequests::default();
        let mut wind_rows = Vec::new();
        let mut skinned_draws = Vec::new();
        let mut static_placements = Vec::with_capacity(snapshot.scene.entity_instance_count());
        let mut placements = Vec::new();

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
        self.static_emit_cache.ensure_sized();
        let mut asm_cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)> = Vec::new();
        let mut last_mat: Option<(MaterialKey, RayMaterial)> = None;
        let resolve_surface =
            |key: MaterialKey,
             tint: u32,
             casts: bool,
             last_mat: &mut Option<(MaterialKey, RayMaterial)>,
             cache: &mut static_emit::StaticEmitCache| {
                let material = if !key.parameters.is_valid() && !key.textures.is_valid() {
                    cache.lookup_material(prep_epoch, key.base, materials)
                } else if let Some((cached_key, cached_mat)) = *last_mat
                    && cached_key == key
                {
                    cached_mat
                } else {
                    let slot = materials(key);
                    *last_mat = Some((key, slot));
                    slot
                };
                Surface {
                    material,
                    tint,
                    casts,
                }
            };
        let mut touch_state = TouchState {
            prep_epoch,
            epoch: self.epoch,
            asset_dag_id,
            touch_l1: &mut self.touch_l1,
            touched: &mut self.touched,
            bottom: &mut self.bottom,
            missing_khr: &mut missing_khr,
            active_aids: &mut active_aids,
            active_aids_seen: &mut active_aids_seen,
        };

        for item in snapshot.scene.instances() {
            let model = item.model_at(origin);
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
                if let Some(assembly) = assembly {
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
                        touch_state.touch(id);
                        let part_tint = pack_unorm8x4(std::array::from_fn(|i| tint[i] * p.tint[i]));
                        let surface = Surface {
                            material: self.static_emit_cache.lookup_material(
                                prep_epoch,
                                part.material.id,
                                materials,
                            ),
                            tint: part_tint,
                            casts,
                        };
                        if is_dynamic {
                            placements.push((id, part_model, part_prev, surface));
                        } else {
                            static_placements.push((id, part_model, surface));
                        }
                    }
                }
            } else if item.skin().count > 0
                && !item.geometry().wind
                && item.skin().offset as usize + item.skin().count as usize <= uploaded
                && is_valid_affine(model)
            {
                let id = item.geometry().mesh.id;
                if !id.is_valid() {
                    continue;
                }
                touch_state.touch(id);
                let surface = resolve_surface(
                    item.surface().material,
                    pack_unorm8x4(item.surface().tint),
                    item.geometry().cast_shadow,
                    &mut last_mat,
                    &mut self.static_emit_cache,
                );
                let dist_sq = (model.w_axis.truncate() - cam_in_origin).length_squared();
                if let Some(&aid) = asset_dag_id.get(&id)
                    && dist_sq < SKIN_MAX_DIST_M * SKIN_MAX_DIST_M
                {
                    let tier = u8::from(dist_sq >= SKIN_NEAR_DIST_M * SKIN_NEAR_DIST_M);
                    skinned_draws.push(SkinnedDraw {
                        id,
                        aid,
                        skin_offset: item.skin().offset,
                        prev_skin_offset: previous_base(item),
                        skin_count: item.skin().count,
                        tier,
                        dist_sq,
                        model,
                        previous: previous_model(item),
                        surface,
                    });
                } else {
                    placements.push((id, model, previous_model(item), surface));
                }
            } else {
                let id = item.geometry().mesh.id;
                if !id.is_valid() || !is_valid_affine(model) {
                    continue;
                }
                touch_state.touch(id);
                let surface = resolve_surface(
                    item.surface().material,
                    pack_unorm8x4(item.surface().tint),
                    item.geometry().cast_shadow,
                    &mut last_mat,
                    &mut self.static_emit_cache,
                );
                // Wind range gates deformation only. Far plants and indexed meshes
                // still contribute their ordinary BLAS to reflections and shadows.
                if use_wind
                    && item.geometry().wind
                    && item.geometry().policy.mode != GeometryMode::Traditional
                {
                    let skin = item.skin();
                    let d2 = (model.w_axis.truncate() - cam_in_origin).length_squared();
                    if skin.count > 0
                        && skin.offset.saturating_add(skin.count) as usize <= uploaded
                        && wind_requests.observe(
                            id,
                            skin.offset,
                            previous_base(item),
                            skin.count,
                            d2,
                        )
                    {
                        wind_rows.push((id, skin.offset, model, previous_model(item), surface));
                        continue;
                    }
                }
                if item.dynamic() {
                    placements.push((id, model, previous_model(item), surface));
                } else {
                    static_placements.push((id, model, surface));
                }
            }
        }

        let blocks = &snapshot.scene.static_frame;
        let wind_base = self.persistent.collect_static_wind(
            blocks,
            blocks.valid_wind(uploaded).filter(|_| use_wind),
            snapshot.camera.world_pos,
            &mut wind_requests,
        );
        for page in blocks
            .pages
            .iter()
            .chain(&blocks.fast_geo_pages)
            .chain(&blocks.prewarm)
        {
            touch_state.touch(page.mesh);
        }

        CollectedMegaFrame {
            missing_khr,
            active_aids,
            wind_requests,
            wind_rows,
            skinned_draws,
            static_placements,
            placements,
            wind_base,
        }
    }
}
