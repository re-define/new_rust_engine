//! Shared (`Arc<RenderColumns>`) and transient entity batch resolution for `sync_instances`.

use super::{
    CachedSharedGroup, CachedSharedPage, SyncAccum, SyncContext, draw_flags, resolve_skin_slice,
};
use crate::gpu_scene::*;
use crate::snapshot::RenderBatchRef;

#[derive(Default)]
struct RunCache {
    last_mesh_key: Option<(AssetId, ClusterGeometryComponent)>,
    last_mesh_val: Option<MeshDrawInfo>,
    last_mat_key: Option<MaterialKey>,
    last_mat_idx: u32,
}

struct ResolvedDraw {
    is_dag: bool,
    mesh_idx: u32,
    mat_idx: u32,
    revision: u32,
    group: u32,
    asm_offset: u32,
    asm_count: u32,
}

struct DrawMotion {
    prev_model_idx: u32,
    skin_off: u32,
    prev_skin_off: u32,
    skin_cnt: u32,
    motion_invalid: bool,
}

fn build_draw_instance(
    ctx: &SyncContext,
    item: &crate::RenderItem<'_>,
    draw: &ResolvedDraw,
    flags: u32,
    motion: DrawMotion,
) -> GpuDrawInstance {
    let m_rows = mat4_to_rows3(item.model_at(ctx.scene_origin));
    let bc_scene = item.bounds_center_at(ctx.scene_origin);
    GpuDrawInstance {
        model_row0: m_rows[0],
        model_row1: m_rows[1],
        model_row2: m_rows[2],
        bounds_sphere: [bc_scene.x, bc_scene.y, bc_scene.z, item.bounds().radius],
        tint_packed: pack_unorm8x4(item.surface().tint),
        mesh_and_material: GpuDrawInstance::pack_mesh_and_material(draw.mesh_idx, draw.mat_idx),
        prev_model_and_group: GpuDrawInstance::pack_prev_model_and_group(
            motion.prev_model_idx,
            draw.group,
        ),
        skin_offset: motion.skin_off,
        prev_skin_offset: motion.prev_skin_off,
        flags_and_skin: flags
            | if motion.motion_invalid {
                INST_FLAG_MOTION_INVALID
            } else {
                0
            }
            | (motion.skin_cnt.min(255) << 16),
        assembly_slice: GpuDrawInstance::pack_assembly_slice(draw.asm_offset, draw.asm_count),
        motion_key: instances::history_key(item.entity(), draw.revision),
    }
}

impl GpuSceneCache {
    #[inline]
    fn resolve_mesh_cached(
        &mut self,
        mesh_key: (AssetId, ClusterGeometryComponent),
        assets: &AssetRegistry,
        run_cache: &mut RunCache,
    ) -> Result<Option<MeshDrawInfo>> {
        if run_cache.last_mesh_key != Some(mesh_key) {
            run_cache.last_mesh_val = self.ensure_mesh_uploaded(mesh_key.0, mesh_key.1, assets)?;
            run_cache.last_mesh_key = Some(mesh_key);
        }
        Ok(run_cache.last_mesh_val)
    }

    #[inline]
    fn resolve_material_cached(
        &mut self,
        key: MaterialKey,
        assets: &AssetRegistry,
        run_cache: &mut RunCache,
    ) -> Result<u32> {
        if !key.base.is_valid() {
            return Ok(0);
        }
        if run_cache.last_mat_key == Some(key) {
            return Ok(run_cache.last_mat_idx);
        }
        let resolved = self.ensure_material_slot(key, assets)?;
        run_cache.last_mat_key = Some(key);
        run_cache.last_mat_idx = resolved;
        Ok(resolved)
    }

    #[inline]
    fn hint_dag_item(&mut self, ctx: &SyncContext, item: &crate::RenderItem<'_>, dag: u32) {
        let delta = item.bounds_center_at(ctx.cam_wp);
        let radius = item.bounds().radius;
        if delta.dot(ctx.forward) + radius > 0.0 {
            let m = item.transform().rotation_scale;
            let scale = m
                .x_axis
                .length_squared()
                .max(m.y_axis.length_squared())
                .max(m.z_axis.length_squared())
                .sqrt();
            self.world.geom_streaming.hint_view(
                dag,
                ctx.focal_px * scale / (delta.length() - radius).max(0.25),
            );
        }
    }

    pub(super) fn sync_entity_batches(
        &mut self,
        ctx: &SyncContext,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        acc: &mut SyncAccum,
    ) -> Result<()> {
        let mut run_cache = RunCache::default();
        for batch in snapshot.scene.batch_refs() {
            match batch {
                RenderBatchRef::Shared(arc_cols) => {
                    self.sync_shared_page(ctx, arc_cols, assets, acc, &mut run_cache)?;
                }
                RenderBatchRef::Transient(cols, range) => {
                    self.sync_transient_batch(ctx, cols, range, assets, acc, &mut run_cache)?;
                }
            }
        }
        // Periodically prune retired `Arc<RenderColumns>` cache entries so unloaded cells free promptly.
        if self.world.shared_page_cache.len() > 256 || self.world.frame_stamp.is_multiple_of(64) {
            let stamp = self.world.frame_stamp;
            self.world.shared_page_cache.retain(|_, entry| {
                entry.weak.strong_count() > 0 && stamp.saturating_sub(entry.last_used_frame) <= 32
            });
        }
        Ok(())
    }

    fn sync_shared_page(
        &mut self,
        ctx: &SyncContext,
        arc_cols: &Arc<crate::snapshot::RenderColumns>,
        assets: &AssetRegistry,
        acc: &mut SyncAccum,
        run_cache: &mut RunCache,
    ) -> Result<()> {
        if arc_cols.is_empty() {
            return Ok(());
        }
        debug_assert!(
            arc_cols.history.is_empty(),
            "RenderBatch::Shared pages must contain immutable static rows only"
        );
        let ptr_key = Arc::as_ptr(arc_cols) as usize;
        if self.try_replay_shared_page(ptr_key, arc_cols, ctx, acc) {
            return Ok(());
        }

        // Cold static `Arc<RenderColumns>` page: resolve once and cache across frames.
        let n = arc_cols.len();
        let mut c_foliage = 0u32;
        let mut c_dag = 0u32;
        let mut c_asm = 0u32;
        let mut c_depth = 1u32;
        let mut c_tris = 0u64;
        let mut any_skin = false;
        let mut touched_meshes = Vec::<u32>::new();
        let mut touched_materials = Vec::<u32>::new();
        let mut touched_assemblies = Vec::<AssetId>::new();
        let mut indexed_groups = Vec::<CachedSharedGroup>::new();
        let mut entities = Vec::with_capacity(n);
        let mut rows = Vec::with_capacity(n);
        let mut skins = Vec::new();

        for row_idx in 0..n {
            let item = arc_cols.item(row_idx);
            let geometry = item.geometry();
            c_foliage += u32::from(geometry.wind);
            let flags = draw_flags(
                geometry.cast_shadow,
                item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M,
                geometry.wind,
            ) | (u32::from(geometry.coverage) << 24);
            let sk = *item.skin();
            let (skin_off, prev_skin_off, skin_cnt) =
                resolve_skin_slice(&sk, ctx.uploaded_skin_count);
            if (sk.count > 0 || sk.offset != u32::MAX) && !any_skin {
                any_skin = true;
                skins.resize(
                    rows.len(),
                    crate::RenderSkin {
                        offset: u32::MAX,
                        previous: u32::MAX,
                        count: 0,
                    },
                );
            }

            let draw = if geometry.assembly.is_valid() {
                let Some(assembly) = self.ensure_assembly_uploaded(geometry.assembly, assets)?
                else {
                    continue;
                };
                if !touched_assemblies.contains(&geometry.assembly) {
                    touched_assemblies.push(geometry.assembly);
                }
                c_dag += 1;
                c_asm += 1;
                c_depth = c_depth.max(assembly.depth);
                c_tris += assembly.triangles;
                ResolvedDraw {
                    is_dag: true,
                    mesh_idx: 0,
                    mat_idx: 0,
                    revision: assembly.revision,
                    group: 0,
                    asm_offset: assembly.offset,
                    asm_count: assembly.count,
                }
            } else {
                let Some(mesh) = self.resolve_mesh_cached(
                    (geometry.mesh.id, geometry.policy),
                    assets,
                    run_cache,
                )?
                else {
                    continue;
                };
                if !touched_meshes.contains(&mesh.mesh_idx) {
                    touched_meshes.push(mesh.mesh_idx);
                }
                let mat_idx =
                    self.resolve_material_cached(item.surface().material, assets, run_cache)?;
                if mat_idx != 0 && !touched_materials.contains(&mat_idx) {
                    touched_materials.push(mat_idx);
                }
                if let Some(dag) = mesh.dag {
                    self.hint_dag_item(ctx, &item, dag);
                    c_dag += 1;
                    c_depth = c_depth.max(mesh.bvh_depth);
                }
                let two_sided = mesh.dag.is_none()
                    && (!mesh.backface_cullable
                        || self.world.surfaces.is_double_sided(mat_idx)
                        || item.transform().rotation_scale.determinant() < 0.0);
                let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(mat_idx);
                let group = acc.indexed.add(&mesh, flags, 1, two_sided, has_discard);
                if mesh.dag.is_none() {
                    if let Some(grp) = indexed_groups
                        .iter_mut()
                        .find(|g| g.mesh.mesh_idx == mesh.mesh_idx && g.flags == flags)
                    {
                        grp.count += 1;
                        grp.two_sided |= two_sided;
                        grp.has_discard |= has_discard;
                    } else {
                        indexed_groups.push(CachedSharedGroup {
                            mesh,
                            flags,
                            count: 1,
                            two_sided,
                            has_discard,
                        });
                    }
                }
                c_tris += (mesh.index_count as u64) / 3;
                ResolvedDraw {
                    is_dag: mesh.dag.is_some(),
                    mesh_idx: mesh.mesh_idx,
                    mat_idx,
                    revision: mesh.revision,
                    group,
                    asm_offset: 0,
                    asm_count: 0,
                }
            };

            let inst = build_draw_instance(
                ctx,
                &item,
                &draw,
                flags,
                DrawMotion {
                    prev_model_idx: PREV_MODEL_NONE,
                    skin_off,
                    prev_skin_off,
                    skin_cnt,
                    motion_invalid: skin_cnt.min(255) != sk.count || prev_skin_off != sk.previous,
                },
            );
            entities.push(item.entity());
            rows.push((draw.is_dag, inst));
            if any_skin {
                skins.push(sk);
            }
        }

        acc.skeletal_foliage_cnt += c_foliage;
        acc.dag_inst_cnt += c_dag;
        acc.asm_inst_cnt += c_asm;
        acc.max_bvh_depth = acc.max_bvh_depth.max(c_depth);
        acc.tri_sum += c_tris;
        self.world.sync_entities.extend_from_slice(&entities);
        self.world.sync_rows.extend_from_slice(&rows);
        // A missing mesh or assembly can arrive without invalidating existing slots.
        // Never replay a partial page as though it covered every source row.
        if rows.len() != n {
            self.world.shared_page_cache.remove(&ptr_key);
            return Ok(());
        }
        let frame_stamp = self.world.frame_stamp;
        self.world.shared_page_cache.insert(
            ptr_key,
            CachedSharedPage {
                weak: Arc::downgrade(arc_cols),
                mesh_edits: self.world.mesh_edits,
                surface_edits: self.world.surfaces.pool_edits,
                assembly_edits: self.world.assembly_edits,
                scene_origin: ctx.scene_origin,
                last_used_frame: frame_stamp,
                skeletal_foliage_cnt: c_foliage,
                dag_inst_cnt: c_dag,
                asm_inst_cnt: c_asm,
                max_bvh_depth: c_depth,
                tri_sum: c_tris,
                any_skin,
                touched_meshes,
                touched_materials,
                touched_assemblies,
                indexed_groups,
                entities,
                rows,
                skins,
            },
        );
        Ok(())
    }

    fn try_replay_shared_page(
        &mut self,
        ptr_key: usize,
        arc_cols: &Arc<crate::snapshot::RenderColumns>,
        ctx: &SyncContext,
        acc: &mut SyncAccum,
    ) -> bool {
        let w = &mut self.world;
        let frame_stamp = w.frame_stamp;
        let mesh_edits = w.mesh_edits;
        let surface_edits = w.surfaces.pool_edits;
        let assembly_edits = w.assembly_edits;
        let Some(entry) = w.shared_page_cache.get_mut(&ptr_key).filter(|e| {
            e.weak.strong_count() > 0
                && std::ptr::eq(e.weak.as_ptr(), Arc::as_ptr(arc_cols))
                && e.mesh_edits == mesh_edits
                && e.surface_edits == surface_edits
                && e.assembly_edits == assembly_edits
                && e.scene_origin == ctx.scene_origin
        }) else {
            return false;
        };
        entry.last_used_frame = frame_stamp;
        acc.skeletal_foliage_cnt += entry.skeletal_foliage_cnt;
        acc.dag_inst_cnt += entry.dag_inst_cnt;
        acc.asm_inst_cnt += entry.asm_inst_cnt;
        acc.max_bvh_depth = acc.max_bvh_depth.max(entry.max_bvh_depth);
        acc.tri_sum += entry.tri_sum;
        for grp in &entry.indexed_groups {
            let _ = acc.indexed.add(
                &grp.mesh,
                grp.flags,
                grp.count,
                grp.two_sided,
                grp.has_discard,
            );
        }
        for &mesh_idx in &entry.touched_meshes {
            let i = mesh_idx as usize;
            if i >= w.mesh_slot_touched.len() {
                w.mesh_slot_touched.resize(i + 1, 0);
            }
            w.mesh_slot_touched[i] = frame_stamp;
        }
        for &mat_idx in &entry.touched_materials {
            w.surfaces.touch_slot(mat_idx);
        }
        for &asm_id in &entry.touched_assemblies {
            if let Some(a) = w.asset_to_assembly_slice.get_mut(&asm_id) {
                a.touched = frame_stamp;
            }
        }
        w.sync_entities.extend_from_slice(&entry.entities);
        if !entry.any_skin {
            w.sync_rows.extend_from_slice(&entry.rows);
        } else {
            for (idx, &(is_dag, mut inst)) in entry.rows.iter().enumerate() {
                let sk = entry.skins[idx];
                if sk.count > 0 {
                    let (so, spo, sc) = resolve_skin_slice(&sk, ctx.uploaded_skin_count);
                    inst.skin_offset = so;
                    inst.prev_skin_offset = spo;
                    let invalid = sc.min(255) != sk.count || spo != sk.previous;
                    let base = (inst.flags_and_skin & !(0x00FF_0000 | INST_FLAG_MOTION_INVALID))
                        | if invalid { INST_FLAG_MOTION_INVALID } else { 0 };
                    inst.flags_and_skin = base | (sc.min(255) << 16);
                }
                w.sync_rows.push((is_dag, inst));
            }
        }
        true
    }

    fn sync_transient_batch(
        &mut self,
        ctx: &SyncContext,
        cols: &crate::snapshot::RenderColumns,
        range: std::ops::Range<usize>,
        assets: &AssetRegistry,
        acc: &mut SyncAccum,
        run_cache: &mut RunCache,
    ) -> Result<()> {
        for row_idx in range {
            let item = cols.item(row_idx);
            let geometry = item.geometry();
            acc.skeletal_foliage_cnt += u32::from(geometry.wind);
            let flags = draw_flags(
                geometry.cast_shadow,
                item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M,
                geometry.wind && !item.dynamic(),
            ) | (u32::from(geometry.coverage) << 24);

            let draw = if geometry.assembly.is_valid() {
                let Some(assembly) = self.ensure_assembly_uploaded(geometry.assembly, assets)?
                else {
                    continue;
                };
                acc.dag_inst_cnt += 1;
                acc.asm_inst_cnt += 1;
                acc.max_bvh_depth = acc.max_bvh_depth.max(assembly.depth);
                acc.tri_sum += assembly.triangles;
                ResolvedDraw {
                    is_dag: true,
                    mesh_idx: 0,
                    mat_idx: 0,
                    revision: assembly.revision,
                    group: 0,
                    asm_offset: assembly.offset,
                    asm_count: assembly.count,
                }
            } else {
                let Some(mesh) = self.resolve_mesh_cached(
                    (geometry.mesh.id, geometry.policy),
                    assets,
                    run_cache,
                )?
                else {
                    continue;
                };
                let mat_idx =
                    self.resolve_material_cached(item.surface().material, assets, run_cache)?;
                if let Some(dag) = mesh.dag {
                    self.hint_dag_item(ctx, &item, dag);
                    acc.dag_inst_cnt += 1;
                    acc.max_bvh_depth = acc.max_bvh_depth.max(mesh.bvh_depth);
                }
                let two_sided = mesh.dag.is_none()
                    && (!mesh.backface_cullable
                        || self.world.surfaces.is_double_sided(mat_idx)
                        || item.transform().rotation_scale.determinant() < 0.0);
                let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(mat_idx);
                let group = acc.indexed.add(&mesh, flags, 1, two_sided, has_discard);
                acc.tri_sum += (mesh.index_count as u64) / 3;
                ResolvedDraw {
                    is_dag: mesh.dag.is_some(),
                    mesh_idx: mesh.mesh_idx,
                    mat_idx,
                    revision: mesh.revision,
                    group,
                    asm_offset: 0,
                    asm_count: 0,
                }
            };

            let (skin_off, prev_skin_off, skin_cnt) =
                resolve_skin_slice(item.skin(), ctx.uploaded_skin_count);
            let prev_model_idx =
                if item.dynamic() && self.world.sync_motion.len() < Self::MAX_DYNAMIC_PREV_MODELS {
                    let pm_idx = self.world.sync_motion.len() as u32;
                    let pr = mat4_to_rows3(item.previous_model_at(ctx.cam_wp));
                    self.world.sync_motion.push(GpuPrevModel {
                        row0: pr[0],
                        row1: pr[1],
                        row2: pr[2],
                    });
                    pm_idx
                } else {
                    PREV_MODEL_NONE
                };
            let inst = build_draw_instance(
                ctx,
                &item,
                &draw,
                flags,
                DrawMotion {
                    prev_model_idx,
                    skin_off,
                    prev_skin_off,
                    skin_cnt,
                    motion_invalid: !item.motion_valid()
                        || (item.dynamic() && prev_model_idx == PREV_MODEL_NONE)
                        || skin_cnt.min(255) != item.skin().count
                        || prev_skin_off != item.skin().previous,
                },
            );
            self.world.sync_entities.push(item.entity());
            self.world.sync_rows.push((draw.is_dag, inst));
        }
        Ok(())
    }
}
