//! MegaGeometry per-frame instance, assembly, skinned actor, and near-field wind collector.

use super::{CachedRaySharedPage, CollectedMegaFrame, SkinnedDraw};
use crate::ray_scene::assembly::{
    AssemblyCache, AssemblyExpandCtx, previous_model, previous_skin_offset,
};
use crate::ray_scene::dag_blas::DagBlasPool;
use crate::ray_scene::deformed_mega::{SKIN_MAX_DIST_M, SKIN_NEAR_DIST_M, WindRequests};
use crate::ray_scene::static_emit::{StaticEmitCache, l1_slot};
use crate::ray_scene::surfaces::{Blas, Surface};
use crate::ray_scene::{RayMaterial, RayScene, is_valid_affine, transform};
use crate::{RenderItem, RenderSnapshot, snapshot::pack_unorm8x4};
use engine_assets::{AssetRegistry, GeometryMode, MaterialKey};
use engine_core::AssetId;
use engine_render_api::snapshot::RenderBatchRef;
use glam::Mat4;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

pub(super) struct CollectMegaInput<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub assets: &'a AssetRegistry,
    pub origin: glam::DVec3,
    pub surface_pool_edits: u32,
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
        let idx = l1_slot::<12>(id);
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

struct SurfaceResolver<'a> {
    prep_epoch: u64,
    materials: &'a dyn Fn(MaterialKey) -> RayMaterial,
    cache: &'a mut StaticEmitCache,
    last_mat: Option<(MaterialKey, RayMaterial)>,
}

impl SurfaceResolver<'_> {
    #[inline]
    fn resolve(&mut self, key: MaterialKey, tint: u32, casts: bool) -> Surface {
        let material = if !key.parameters.is_valid() && !key.textures.is_valid() {
            self.cache
                .lookup_material(self.prep_epoch, key.base, self.materials)
        } else if let Some((cached_key, cached_mat)) = self.last_mat
            && cached_key == key
        {
            cached_mat
        } else {
            let slot = (self.materials)(key);
            self.last_mat = Some((key, slot));
            slot
        };
        Surface {
            material,
            tint,
            casts,
        }
    }
}

struct BatchAccum {
    pure_static_rows: Option<Vec<(AssetId, [f32; 12], Surface)>>,
    pure_static_meshes: Vec<AssetId>,
    can_cache: bool,
}

struct ItemCollectEnv<'a> {
    asm_ctx: AssemblyExpandCtx<'a>,
    cam_in_origin: glam::Vec3,
    use_wind: bool,
    asset_dag_id: &'a HashMap<AssetId, u32>,
}

struct ItemCollectOut {
    wind_requests: WindRequests,
    wind_rows: Vec<(AssetId, u32, Mat4, Mat4, Surface)>,
    skinned_draws: Vec<SkinnedDraw>,
    static_placements: Vec<(AssetId, Mat4, Surface)>,
    placements: Vec<(AssetId, Mat4, Mat4, Surface)>,
}

fn collect_skinned_item(
    item: RenderItem<'_>,
    model: Mat4,
    env: &ItemCollectEnv<'_>,
    touch: &mut TouchState<'_>,
    resolver: &mut SurfaceResolver<'_>,
    out: &mut ItemCollectOut,
) {
    let id = item.geometry().mesh.id;
    if !id.is_valid() {
        return;
    }
    touch.touch(id);
    let surface = resolver.resolve(
        item.surface().material,
        pack_unorm8x4(item.surface().tint),
        item.geometry().cast_shadow,
    );
    let skin = item.skin();
    let dist_sq = (model.w_axis.truncate() - env.cam_in_origin).length_squared();
    let previous = previous_model(item, env.asm_ctx.origin, model);
    if let Some(&aid) = env.asset_dag_id.get(&id)
        && dist_sq < SKIN_MAX_DIST_M * SKIN_MAX_DIST_M
    {
        out.skinned_draws.push(SkinnedDraw {
            id,
            aid,
            skin_offset: skin.offset,
            prev_skin_offset: previous_skin_offset(item, env.asm_ctx.uploaded),
            skin_count: skin.count,
            tier: u8::from(dist_sq >= SKIN_NEAR_DIST_M * SKIN_NEAR_DIST_M),
            dist_sq,
            model,
            previous,
            surface,
        });
    } else {
        out.placements.push((id, model, previous, surface));
    }
}

fn collect_batch_item(
    item: RenderItem<'_>,
    env: &ItemCollectEnv<'_>,
    asm_cache: &mut AssemblyCache,
    touch: &mut TouchState<'_>,
    resolver: &mut SurfaceResolver<'_>,
    batch: &mut BatchAccum,
    out: &mut ItemCollectOut,
) {
    let origin = env.asm_ctx.origin;
    let model = item.model_at(origin);
    if item.geometry().assembly.is_valid() {
        batch.can_cache = false;
        asm_cache.for_each_part(&env.asm_ctx, item, model, |part| {
            touch.touch(part.mesh_id);
            let surface = Surface {
                material: resolver.cache.lookup_material(
                    resolver.prep_epoch,
                    part.material_id,
                    resolver.materials,
                ),
                tint: part.tint,
                casts: part.casts,
            };
            if part.is_dynamic {
                out.placements
                    .push((part.mesh_id, part.model, part.previous, surface));
            } else {
                out.static_placements
                    .push((part.mesh_id, part.model, surface));
            }
        });
        return;
    }

    let skin = item.skin();
    if skin.count > 0
        && !item.geometry().wind
        && skin.offset as usize + skin.count as usize <= env.asm_ctx.uploaded
        && is_valid_affine(model)
    {
        batch.can_cache = false;
        collect_skinned_item(item, model, env, touch, resolver, out);
        return;
    }

    let id = item.geometry().mesh.id;
    if !id.is_valid() || !is_valid_affine(model) {
        return;
    }
    touch.touch(id);
    let surface = resolver.resolve(
        item.surface().material,
        pack_unorm8x4(item.surface().tint),
        item.geometry().cast_shadow,
    );
    if item.geometry().wind || item.dynamic() || skin.count > 0 {
        batch.can_cache = false;
    }
    // Wind range gates deformation only. Far plants and indexed meshes
    // still contribute their ordinary BLAS to reflections and shadows.
    if env.use_wind
        && item.geometry().wind
        && item.geometry().policy.mode != GeometryMode::Traditional
    {
        let d2 = (model.w_axis.truncate() - env.cam_in_origin).length_squared();
        if skin.count > 0
            && skin.offset.saturating_add(skin.count) as usize <= env.asm_ctx.uploaded
            && out.wind_requests.observe(
                id,
                skin.offset,
                previous_skin_offset(item, env.asm_ctx.uploaded),
                skin.count,
                d2,
            )
        {
            out.wind_rows.push((
                id,
                skin.offset,
                model,
                previous_model(item, origin, model),
                surface,
            ));
            return;
        }
    }
    if item.dynamic() {
        out.placements
            .push((id, model, previous_model(item, origin, model), surface));
    } else if batch.can_cache {
        if let Some(rows) = batch.pure_static_rows.as_mut() {
            if batch.pure_static_meshes.last() != Some(&id) {
                batch.pure_static_meshes.push(id);
            }
            rows.push((id, transform(model), surface));
        }
    } else {
        out.static_placements.push((id, model, surface));
    }
}

fn try_reuse_shared_batch(
    shared_page_cache: &mut HashMap<usize, CachedRaySharedPage>,
    arc_cols: &Arc<crate::snapshot::RenderColumns>,
    meta: (glam::DVec3, u32, u64),
    touch: &mut TouchState<'_>,
    cached_static_pages: &mut Vec<usize>,
) -> bool {
    let ptr_key = Arc::as_ptr(arc_cols) as usize;
    let Some(entry) = shared_page_cache.get_mut(&ptr_key).filter(|e| {
        e.weak.strong_count() > 0
            && std::ptr::eq(e.weak.as_ptr(), Arc::as_ptr(arc_cols))
            && e.origin == meta.0
            && e.surface_pool_edits == meta.1
    }) else {
        return false;
    };
    entry.last_epoch = meta.2;
    for &id in &entry.touched_meshes {
        touch.touch(id);
    }
    cached_static_pages.push(ptr_key);
    true
}

fn commit_shared_batch(
    shared_page_cache: &mut HashMap<usize, CachedRaySharedPage>,
    arc_cols: &Arc<crate::snapshot::RenderColumns>,
    mut batch: BatchAccum,
    meta: (glam::DVec3, u32, u64),
    cached_static_pages: &mut Vec<usize>,
    static_placements: &mut Vec<(AssetId, Mat4, Surface)>,
) {
    let ptr_key = Arc::as_ptr(arc_cols) as usize;
    let Some(rows) = batch.pure_static_rows else {
        return;
    };
    if batch.can_cache {
        batch.pure_static_meshes.sort_unstable();
        batch.pure_static_meshes.dedup();
        shared_page_cache.insert(
            ptr_key,
            CachedRaySharedPage {
                weak: Arc::downgrade(arc_cols),
                origin: meta.0,
                surface_pool_edits: meta.1,
                last_epoch: meta.2,
                touched_meshes: batch.pure_static_meshes,
                static_rows: rows,
            },
        );
        cached_static_pages.push(ptr_key);
    } else if !rows.is_empty() {
        // Flush any rows accumulated before a dynamic/wind/assembly item appeared.
        for (id, t, surf) in rows {
            let m = Mat4::from_cols_array(&[
                t[0], t[4], t[8], 0.0, t[1], t[5], t[9], 0.0, t[2], t[6], t[10], 0.0, t[3], t[7],
                t[11], 1.0,
            ]);
            static_placements.push((id, m, surf));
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
            surface_pool_edits,
            cam_in_origin,
            prep_epoch,
            use_wind,
            asset_dag_id,
            materials,
        } = input;
        let mut missing_khr: BTreeSet<AssetId> = BTreeSet::new();
        let mut active_aids: Vec<u32> = Vec::new();
        let mut active_aids_seen: HashSet<u32> = HashSet::new();
        let mut cached_static_pages = Vec::new();
        let mut out = ItemCollectOut {
            wind_requests: WindRequests::default(),
            wind_rows: Vec::new(),
            skinned_draws: Vec::new(),
            static_placements: Vec::new(),
            placements: Vec::new(),
        };

        let matrices = &snapshot.scene.skin_matrices;
        let uploaded = matrices.len().min(crate::GpuSceneCache::MAX_SKIN_MATRICES);
        let env = ItemCollectEnv {
            asm_ctx: AssemblyExpandCtx {
                assets,
                origin,
                matrices,
                uploaded,
            },
            cam_in_origin,
            use_wind,
            asset_dag_id,
        };

        self.static_emit_cache.ensure_sized();
        let mut asm_cache = AssemblyCache::new();
        let mut resolver = SurfaceResolver {
            prep_epoch,
            materials,
            cache: &mut self.static_emit_cache,
            last_mat: None,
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

        // Periodically prune expired shared ray pages so dropped cells free cache memory.
        if (prep_epoch & 63) == 0 && !self.shared_page_cache.is_empty() {
            self.shared_page_cache.retain(|_, e| {
                e.weak.strong_count() > 0 && prep_epoch.saturating_sub(e.last_epoch) <= 120
            });
        }

        for batch in snapshot.scene.batch_refs() {
            let (cols, range, cache_arc) = match batch {
                RenderBatchRef::Shared(arc_cols) => {
                    if try_reuse_shared_batch(
                        &mut self.shared_page_cache,
                        arc_cols,
                        (origin, surface_pool_edits, prep_epoch),
                        &mut touch_state,
                        &mut cached_static_pages,
                    ) {
                        continue;
                    }
                    (arc_cols.as_ref(), 0..arc_cols.len(), Some(arc_cols))
                }
                RenderBatchRef::Transient(cols, range) => (cols, range, None),
            };
            let mut accum = BatchAccum {
                pure_static_rows: cache_arc.map(|_| Vec::with_capacity(range.len())),
                pure_static_meshes: Vec::new(),
                can_cache: cache_arc.is_some(),
            };
            for idx in range {
                collect_batch_item(
                    cols.item(idx),
                    &env,
                    &mut asm_cache,
                    &mut touch_state,
                    &mut resolver,
                    &mut accum,
                    &mut out,
                );
            }
            if let Some(arc_cols) = cache_arc {
                commit_shared_batch(
                    &mut self.shared_page_cache,
                    arc_cols,
                    accum,
                    (origin, surface_pool_edits, prep_epoch),
                    &mut cached_static_pages,
                    &mut out.static_placements,
                );
            }
        }

        let blocks = &snapshot.scene.static_frame;
        let wind_base = self.persistent.collect_static_wind_and_touch(
            blocks,
            blocks.valid_wind(uploaded).filter(|_| use_wind),
            snapshot.camera.world_pos,
            &mut out.wind_requests,
            |id| touch_state.touch(id),
        );
        for page in &blocks.prewarm {
            touch_state.touch(page.mesh);
        }

        CollectedMegaFrame {
            missing_khr,
            active_aids,
            wind_requests: out.wind_requests,
            wind_rows: out.wind_rows,
            skinned_draws: out.skinned_draws,
            cached_static_pages,
            static_placements: out.static_placements,
            placements: out.placements,
            wind_base,
        }
    }
}
