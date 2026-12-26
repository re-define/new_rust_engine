//! Per-frame GPU instance synchronization, dirty-patch scatter, and spatial index updates.

use super::batches::IndexedBatches;
use super::*;
use crate::snapshot::RenderBatchRef;

struct CachedSharedGroup {
    mesh: MeshDrawInfo,
    flags: u32,
    count: u32,
    two_sided: bool,
    has_discard: bool,
}

pub(super) struct CachedSharedPage {
    weak: std::sync::Weak<crate::snapshot::RenderColumns>,
    mesh_edits: u64,
    surface_edits: u32,
    assembly_edits: u64,
    scene_origin: glam::DVec3,
    last_used_frame: u64,
    skeletal_foliage_cnt: u32,
    dag_inst_cnt: u32,
    asm_inst_cnt: u32,
    max_bvh_depth: u32,
    tri_sum: u64,
    any_skin: bool,
    touched_meshes: Vec<u32>,
    touched_materials: Vec<u32>,
    touched_assemblies: Vec<AssetId>,
    indexed_groups: Vec<CachedSharedGroup>,
    entities: Vec<engine_core::EntityId>,
    rows: Vec<(bool, GpuDrawInstance)>,
    skins: Vec<crate::RenderSkin>,
}

#[inline]
fn resolve_skin_slice(
    skin: &crate::RenderSkin,
    uploaded_skin_count: usize,
) -> (u32, u32, u32) {
    if skin.offset != u32::MAX
        && (skin.offset as usize).saturating_add(skin.count as usize) <= uploaded_skin_count
    {
        let p_off = if skin.previous != u32::MAX
            && (skin.previous as usize).saturating_add(skin.count as usize) <= uploaded_skin_count
        {
            skin.previous
        } else {
            skin.offset
        };
        (skin.offset, p_off, skin.count)
    } else {
        (u32::MAX, u32::MAX, 0)
    }
}

/// Both mesh paths use the same caster policy, independent of CPU activity.
pub(super) fn draw_flags(cast: bool, far: bool, static_wind: bool) -> u32 {
    let mut flags = if static_wind {
        INST_FLAG_VSM_STATIC_SKIN
    } else {
        0
    };
    if cast {
        flags |= INST_FLAG_CAST_SHADOW_NEAR;
        if far {
            flags |= INST_FLAG_CAST_SHADOW_FAR;
        }
    }
    flags
}

impl GpuSceneCache {
    pub(super) fn static_binding(
        &mut self,
        page: &engine_assets::StaticPage,
        assets: &AssetRegistry,
    ) -> Result<Option<(MeshDrawInfo, u32)>> {
        let Some(mesh) = self.ensure_mesh_uploaded(page.mesh, page.policy, assets)? else {
            return Ok(None);
        };
        let material = if page.material.is_valid() {
            self.ensure_material_slot(
                MaterialKey {
                    base: page.material,
                    ..Default::default()
                },
                assets,
            )?
        } else {
            0
        };
        Ok(Some((mesh, material)))
    }

    #[inline]
    fn touch_mesh_slot(&mut self, mesh_idx: u32) {
        let i = mesh_idx as usize;
        if i >= self.world.mesh_slot_touched.len() {
            self.world.mesh_slot_touched.resize(i + 1, 0);
        }
        self.world.mesh_slot_touched[i] = self.world.frame_stamp;
    }

    #[inline]
    fn resolve_mesh_l1(
        &mut self,
        id: AssetId,
        policy: ClusterGeometryComponent,
        assets: &AssetRegistry,
    ) -> Result<Option<MeshDrawInfo>> {
        let epoch = self.world.sync_epoch;
        let h = id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (u64::from(policy.mode != GeometryMode::Traditional) << 54)
            ^ (u64::from(policy.allow_voxel_fallback) << 53);
        let idx = (h >> 53) as usize & 2047;
        let entry = self.world.mesh_l1[idx];
        if entry.epoch == epoch && entry.id == id && entry.policy == policy {
            return Ok(Some(entry.info));
        }
        let Some(info) = self.ensure_mesh_uploaded(id, policy, assets)? else {
            return Ok(None);
        };
        self.world.mesh_l1[idx] = MeshL1Entry {
            epoch,
            id,
            policy,
            info,
        };
        Ok(Some(info))
    }

    #[inline]
    fn resolve_base_material_l1(&mut self, base: AssetId, assets: &AssetRegistry) -> Result<u32> {
        if !base.is_valid() {
            return Ok(0);
        }
        let epoch = self.world.sync_epoch;
        let idx = (base.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize & 1023;
        let entry = self.world.mat_l1[idx];
        if entry.epoch == epoch && entry.base == base {
            return Ok(entry.slot);
        }
        let slot = self.ensure_material_slot(
            MaterialKey {
                base,
                ..Default::default()
            },
            assets,
        )?;
        self.world.mat_l1[idx] = MatL1Entry { epoch, base, slot };
        Ok(slot)
    }

    pub(crate) fn sync_instances(
        &mut self,
        slot: usize,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
    ) -> Result<()> {
        self.world.sync_epoch = self.world.sync_epoch.wrapping_add(1).max(1);
        // Quantizing the origin preserves bit-identical transforms on static pages.
        let cam_wp = snapshot.camera.world_pos;
        if !self.world.scene_origin_initialized
            || (cam_wp - self.world.scene_origin).abs().max_element() > 1024.0
        {
            self.world.scene_origin = (cam_wp / 1024.0).floor() * 1024.0;
            self.world.scene_origin_initialized = true;
            self.world.force_full_instance_sync = true;
        }
        let scene_origin = self.world.scene_origin;
        let forward = (snapshot.camera.target - cam_wp)
            .normalize_or_zero()
            .as_vec3();
        let focal_px =
            0.5 * snapshot.camera.height as f32 / (0.5 * snapshot.camera.fov_y_rad).tan();

        let uploaded_skin_count = snapshot
            .scene
            .skin_matrices
            .len()
            .min(Self::MAX_SKIN_MATRICES);
        let entity_cap = snapshot.scene.entity_instance_count();
        self.world.sync_entities.clear();
        self.world.sync_entities.reserve(entity_cap);
        self.world.sync_rows.clear();
        self.world.sync_rows.reserve(entity_cap);
        self.world.sync_motion.clear();

        let mut indexed = IndexedBatches::default();
        let mut skeletal_foliage_cnt = 0u32;
        let mut dag_inst_cnt = 0u32;
        let mut asm_inst_cnt = 0u32;
        let mut max_bvh_depth = 1u32;
        let mut tri_sum = 0u64;
        // 1-entry run-length cache skips repeated HashMap/asset lookups on contiguous runs.
        let mut last_mesh_key: Option<(AssetId, ClusterGeometryComponent)> = None;
        let mut last_mesh_val = None;
        let mut last_mat_key: Option<MaterialKey> = None;
        let mut last_mat_idx: u32 = 0;

        for batch in snapshot.scene.batch_refs() {
            match batch {
                RenderBatchRef::Shared(arc_cols) => {
                    if arc_cols.is_empty() {
                        continue;
                    }
                    debug_assert!(
                        arc_cols.history.is_empty(),
                        "RenderBatch::Shared pages must contain immutable static rows only"
                    );
                    let ptr_key = Arc::as_ptr(arc_cols) as usize;
                    let frame_stamp = self.world.frame_stamp;
                    let mesh_edits = self.world.mesh_edits;
                    let surface_edits = self.world.surfaces.pool_edits;
                    let assembly_edits = self.world.assembly_edits;

                    let cache_hit = {
                        let w = &mut self.world;
                        if let Some(entry) = w.shared_page_cache.get_mut(&ptr_key).filter(|e| {
                            e.weak.strong_count() > 0
                                && std::ptr::eq(e.weak.as_ptr(), Arc::as_ptr(arc_cols))
                                && e.mesh_edits == mesh_edits
                                && e.surface_edits == surface_edits
                                && e.assembly_edits == assembly_edits
                                && e.scene_origin == scene_origin
                        }) {
                            entry.last_used_frame = frame_stamp;
                            skeletal_foliage_cnt += entry.skeletal_foliage_cnt;
                            dag_inst_cnt += entry.dag_inst_cnt;
                            asm_inst_cnt += entry.asm_inst_cnt;
                            max_bvh_depth = max_bvh_depth.max(entry.max_bvh_depth);
                            tri_sum += entry.tri_sum;
                            for grp in &entry.indexed_groups {
                                let _ = indexed.add(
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
                                        let (so, spo, sc) =
                                            resolve_skin_slice(&sk, uploaded_skin_count);
                                        inst.skin_offset = so;
                                        inst.prev_skin_offset = spo;
                                        let invalid = sc.min(255) != sk.count || spo != sk.previous;
                                        let base = (inst.flags_and_skin
                                            & !(0x00FF_0000 | INST_FLAG_MOTION_INVALID))
                                            | if invalid {
                                                INST_FLAG_MOTION_INVALID
                                            } else {
                                                0
                                            };
                                        inst.flags_and_skin = base | (sc.min(255) << 16);
                                    }
                                    w.sync_rows.push((is_dag, inst));
                                }
                            }
                            true
                        } else {
                            false
                        }
                    };
                    if cache_hit {
                        continue;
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
                        let (safe_skin_off, safe_prev_skin_off, safe_skin_cnt) =
                            resolve_skin_slice(&sk, uploaded_skin_count);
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

                        let (is_dag, mesh_idx, mat_idx, revision, group, asm_offset, asm_count) =
                            if geometry.assembly.is_valid() {
                                let Some(assembly) =
                                    self.ensure_assembly_uploaded(geometry.assembly, assets)?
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
                                (
                                    true,
                                    0,
                                    0,
                                    assembly.revision,
                                    0,
                                    assembly.offset,
                                    assembly.count,
                                )
                            } else {
                                let mesh_key = (geometry.mesh.id, geometry.policy);
                                if last_mesh_key != Some(mesh_key) {
                                    last_mesh_val =
                                        self.ensure_mesh_uploaded(mesh_key.0, mesh_key.1, assets)?;
                                    last_mesh_key = Some(mesh_key);
                                }
                                let Some(mesh) = last_mesh_val else {
                                    continue;
                                };
                                if !touched_meshes.contains(&mesh.mesh_idx) {
                                    touched_meshes.push(mesh.mesh_idx);
                                }
                                let key = item.surface().material;
                                let mat_idx = if key.base.is_valid() {
                                    if last_mat_key == Some(key) {
                                        last_mat_idx
                                    } else {
                                        let resolved = self.ensure_material_slot(key, assets)?;
                                        last_mat_key = Some(key);
                                        last_mat_idx = resolved;
                                        resolved
                                    }
                                } else {
                                    0
                                };
                                if mat_idx != 0 && !touched_materials.contains(&mat_idx) {
                                    touched_materials.push(mat_idx);
                                }
                                if let Some(dag) = mesh.dag {
                                    let delta = item.bounds_center_at(cam_wp);
                                    let radius = item.bounds().radius;
                                    if delta.dot(forward) + radius > 0.0 {
                                        let m = item.transform().rotation_scale;
                                        let scale = m
                                            .x_axis
                                            .length_squared()
                                            .max(m.y_axis.length_squared())
                                            .max(m.z_axis.length_squared())
                                            .sqrt();
                                        self.world.geom_streaming.hint_view(
                                            dag,
                                            focal_px * scale / (delta.length() - radius).max(0.25),
                                        );
                                    }
                                    c_dag += 1;
                                    c_depth = c_depth.max(mesh.bvh_depth);
                                }
                                let two_sided = mesh.dag.is_none()
                                    && (!mesh.backface_cullable
                                        || self.world.surfaces.is_double_sided(mat_idx)
                                        || item.transform().rotation_scale.determinant() < 0.0);
                                let has_discard =
                                    mesh.dag.is_none() && self.world.surfaces.is_cutout(mat_idx);
                                let group = indexed.add(&mesh, flags, 1, two_sided, has_discard);
                                if mesh.dag.is_none() {
                                    if let Some(grp) = indexed_groups.iter_mut().find(|g| {
                                        g.mesh.mesh_idx == mesh.mesh_idx && g.flags == flags
                                    }) {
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
                                (
                                    mesh.dag.is_some(),
                                    mesh.mesh_idx,
                                    mat_idx,
                                    mesh.revision,
                                    group,
                                    0,
                                    0,
                                )
                            };

                        let m_rows = mat4_to_rows3(item.model_at(scene_origin));
                        let bc_scene = item.bounds_center_at(scene_origin);
                        let motion_invalid = safe_skin_cnt.min(255) != sk.count
                            || safe_prev_skin_off != sk.previous;
                        let inst = GpuDrawInstance {
                            model_row0: m_rows[0],
                            model_row1: m_rows[1],
                            model_row2: m_rows[2],
                            bounds_sphere: [bc_scene.x, bc_scene.y, bc_scene.z, item.bounds().radius],
                            tint_packed: pack_unorm8x4(item.surface().tint),
                            mesh_and_material: GpuDrawInstance::pack_mesh_and_material(
                                mesh_idx, mat_idx,
                            ),
                            prev_model_and_group: GpuDrawInstance::pack_prev_model_and_group(
                                PREV_MODEL_NONE,
                                group,
                            ),
                            skin_offset: safe_skin_off,
                            prev_skin_offset: safe_prev_skin_off,
                            flags_and_skin: flags
                                | if motion_invalid {
                                    INST_FLAG_MOTION_INVALID
                                } else {
                                    0
                                }
                                | (safe_skin_cnt.min(255) << 16),
                            assembly_slice: GpuDrawInstance::pack_assembly_slice(
                                asm_offset, asm_count,
                            ),
                            motion_key: instances::history_key(item.entity(), revision),
                        };
                        entities.push(item.entity());
                        rows.push((is_dag, inst));
                        if any_skin {
                            skins.push(sk);
                        }
                    }

                    skeletal_foliage_cnt += c_foliage;
                    dag_inst_cnt += c_dag;
                    asm_inst_cnt += c_asm;
                    max_bvh_depth = max_bvh_depth.max(c_depth);
                    tri_sum += c_tris;
                    self.world.sync_entities.extend_from_slice(&entities);
                    self.world.sync_rows.extend_from_slice(&rows);
                    self.world.shared_page_cache.insert(
                        ptr_key,
                        CachedSharedPage {
                            weak: Arc::downgrade(arc_cols),
                            mesh_edits: self.world.mesh_edits,
                            surface_edits: self.world.surfaces.pool_edits,
                            assembly_edits: self.world.assembly_edits,
                            scene_origin,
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
                }
                RenderBatchRef::Transient(cols, range) => {
                    for row_idx in range {
                        let item = cols.item(row_idx);
                        let geometry = item.geometry();
                        skeletal_foliage_cnt += u32::from(geometry.wind);
                        let flags = draw_flags(
                            geometry.cast_shadow,
                            item.bounds().radius >= FAR_SHADOW_MIN_RADIUS_M,
                            geometry.wind && !item.dynamic(),
                        ) | (u32::from(geometry.coverage) << 24);

                        let (is_dag, mesh_idx, mat_idx, revision, group, asm_offset, asm_count) =
                            if geometry.assembly.is_valid() {
                                let Some(assembly) =
                                    self.ensure_assembly_uploaded(geometry.assembly, assets)?
                                else {
                                    continue;
                                };
                                dag_inst_cnt += 1;
                                asm_inst_cnt += 1;
                                max_bvh_depth = max_bvh_depth.max(assembly.depth);
                                tri_sum += assembly.triangles;
                                (
                                    true,
                                    0,
                                    0,
                                    assembly.revision,
                                    0,
                                    assembly.offset,
                                    assembly.count,
                                )
                            } else {
                                let mesh_key = (geometry.mesh.id, geometry.policy);
                                if last_mesh_key != Some(mesh_key) {
                                    last_mesh_val =
                                        self.ensure_mesh_uploaded(mesh_key.0, mesh_key.1, assets)?;
                                    last_mesh_key = Some(mesh_key);
                                }
                                let Some(mesh) = last_mesh_val else {
                                    continue;
                                };
                                let key = item.surface().material;
                                let mat_idx = if key.base.is_valid() {
                                    if last_mat_key == Some(key) {
                                        last_mat_idx
                                    } else {
                                        let resolved = self.ensure_material_slot(key, assets)?;
                                        last_mat_key = Some(key);
                                        last_mat_idx = resolved;
                                        resolved
                                    }
                                } else {
                                    0
                                };
                                if let Some(dag) = mesh.dag {
                                    let delta = item.bounds_center_at(cam_wp);
                                    let radius = item.bounds().radius;
                                    if delta.dot(forward) + radius > 0.0 {
                                        let m = item.transform().rotation_scale;
                                        let scale = m
                                            .x_axis
                                            .length_squared()
                                            .max(m.y_axis.length_squared())
                                            .max(m.z_axis.length_squared())
                                            .sqrt();
                                        self.world.geom_streaming.hint_view(
                                            dag,
                                            focal_px * scale / (delta.length() - radius).max(0.25),
                                        );
                                    }
                                    dag_inst_cnt += 1;
                                    max_bvh_depth = max_bvh_depth.max(mesh.bvh_depth);
                                }
                                let two_sided = mesh.dag.is_none()
                                    && (!mesh.backface_cullable
                                        || self.world.surfaces.is_double_sided(mat_idx)
                                        || item.transform().rotation_scale.determinant() < 0.0);
                                let has_discard =
                                    mesh.dag.is_none() && self.world.surfaces.is_cutout(mat_idx);
                                let group = indexed.add(&mesh, flags, 1, two_sided, has_discard);
                                tri_sum += (mesh.index_count as u64) / 3;
                                (
                                    mesh.dag.is_some(),
                                    mesh.mesh_idx,
                                    mat_idx,
                                    mesh.revision,
                                    group,
                                    0,
                                    0,
                                )
                            };

                        let (safe_skin_off, safe_prev_skin_off, safe_skin_cnt) =
                            resolve_skin_slice(item.skin(), uploaded_skin_count);
                        let prev_model_idx = if item.dynamic()
                            && self.world.sync_motion.len() < Self::MAX_DYNAMIC_PREV_MODELS
                        {
                            let pm_idx = self.world.sync_motion.len() as u32;
                            let pr = mat4_to_rows3(item.previous_model_at(cam_wp));
                            self.world.sync_motion.push(GpuPrevModel {
                                row0: pr[0],
                                row1: pr[1],
                                row2: pr[2],
                            });
                            pm_idx
                        } else {
                            PREV_MODEL_NONE
                        };
                        let m_rows = mat4_to_rows3(item.model_at(scene_origin));
                        let bc_scene = item.bounds_center_at(scene_origin);
                        let motion_invalid = !item.motion_valid()
                            || (item.dynamic() && prev_model_idx == PREV_MODEL_NONE)
                            || safe_skin_cnt.min(255) != item.skin().count
                            || safe_prev_skin_off != item.skin().previous;
                        let inst = GpuDrawInstance {
                            model_row0: m_rows[0],
                            model_row1: m_rows[1],
                            model_row2: m_rows[2],
                            bounds_sphere: [bc_scene.x, bc_scene.y, bc_scene.z, item.bounds().radius],
                            tint_packed: pack_unorm8x4(item.surface().tint),
                            mesh_and_material: GpuDrawInstance::pack_mesh_and_material(
                                mesh_idx, mat_idx,
                            ),
                            prev_model_and_group: GpuDrawInstance::pack_prev_model_and_group(
                                prev_model_idx,
                                group,
                            ),
                            skin_offset: safe_skin_off,
                            prev_skin_offset: safe_prev_skin_off,
                            flags_and_skin: flags
                                | if motion_invalid {
                                    INST_FLAG_MOTION_INVALID
                                } else {
                                    0
                                }
                                | (safe_skin_cnt.min(255) << 16),
                            assembly_slice: GpuDrawInstance::pack_assembly_slice(
                                asm_offset, asm_count,
                            ),
                            motion_key: instances::history_key(item.entity(), revision),
                        };
                        self.world.sync_entities.push(item.entity());
                        self.world.sync_rows.push((is_dag, inst));
                    }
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

        let frame = &snapshot.scene.static_frame;
        let mut blocks = Vec::with_capacity(frame.pages.len() + frame.fast_geo_pages.len());
        let mut stats = crate::StaticBlockStats {
            switches: frame.stats.switches,
            skipped_transitions: u32::from(frame.clipped_transitions),
            fallback_pages: frame.fallback_pages,
            ..Default::default()
        };
        let wind = frame.valid_wind(snapshot.scene.skin_matrices.len());
        // Already-resident static pages rely on GPU `geom_feedback_buf` for exact per-pixel LOD
        // streaming; CPU `hint_view` runs on newly mounted pages, `prewarm` pages, camera cuts,
        // and periodically every 32 frames to avoid ~15,000 redundant dot/sqrt ops every frame.
        let periodic_hint =
            self.world.force_full_instance_sync || snapshot.time.frame_id.is_multiple_of(32);

        // Incremental GPU residency tracking for `RepresentationIndex` HLOD warmup gates:
        // mark currently bound HLOD/prewarm pages in `resident_page_scratch`, then diff once
        // against `resident_page_bits` so GT receives only changed IDs instead of 15,000 IDs/frame.
        if snapshot.time.frame_id <= 1 {
            self.world.resident_page_bits.clear();
        }
        let mut max_hlod_id = 0usize;
        for page in frame.pages.iter().chain(&frame.prewarm) {
            max_hlod_id = max_hlod_id.max(page.id as usize + 1);
        }
        if self.world.resident_page_bits.len() < max_hlod_id {
            self.world.resident_page_bits.resize(max_hlod_id, false);
        }
        self.world.resident_page_frame_mark.clear();
        self.world
            .resident_page_frame_mark
            .resize(self.world.resident_page_bits.len(), false);

        // 1. Bind HLOD / representation pages first so `blocks[0..frame.pages.len()]` matches
        //    `frame.overlap` / `frame.boundary` incoming indices 1:1.
        //    Steady-state resident pages hit `Blocks::lookup_cached` in O(1) (`Arc::ptr_eq`),
        //    skipping `HashMap` mesh/material resolves and `has_mirrored_rows()` scans.
        for page in &frame.pages {
            let (mesh, material, two_sided, has_discard, resolved) = if let Some((m, mat, ts, hd)) =
                self.world.instances.blocks.lookup_cached(
                    page,
                    self.world.mesh_edits,
                    self.world.surfaces.pool_edits,
                ) {
                self.touch_mesh_slot(m.mesh_idx);
                self.world.surfaces.touch_slot(mat);
                (m, mat, ts, hd, None)
            } else {
                let Some(mesh) = self.resolve_mesh_l1(page.mesh, page.policy, assets)? else {
                    continue;
                };
                let material = self.resolve_base_material_l1(page.material, assets)?;
                let two_sided = mesh.dag.is_none()
                    && (!mesh.backface_cullable
                        || self.world.surfaces.is_double_sided(material)
                        || page.has_mirrored_rows());
                let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(material);
                let res = blocks::CachedResolve {
                    mesh_edits: self.world.mesh_edits,
                    surface_edits: self.world.surfaces.pool_edits,
                    mesh,
                    material,
                    two_sided,
                    has_discard,
                };
                (mesh, material, two_sided, has_discard, Some(res))
            };
            let was_resident = self.world.resident_page_bits[page.id as usize];
            self.world.resident_page_frame_mark[page.id as usize] = true;
            if let Some(dag) = mesh.dag
                && !was_resident
            {
                let delta = (page.center - cam_wp).as_vec3();
                if delta.dot(forward) + page.radius > 0. {
                    self.world.geom_streaming.hint_view(
                        dag,
                        focal_px * page.max_scale / (delta.length() - page.radius).max(0.25),
                    );
                }
            }
            let n = page.rows.len() as u32;
            stats.pages += 1;
            stats.rows += n;
            stats.aggregated_pages += u32::from(page.is_aggregate());
            stats.merged_rows_saved += page.original_rows - n;
            let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind);
            if mesh.dag.is_some() {
                dag_inst_cnt += n;
                max_bvh_depth = max_bvh_depth.max(mesh.bvh_depth);
            } else {
                stats.indexed_rows += n;
            }
            if page.wind {
                skeletal_foliage_cnt += n;
            }
            tri_sum += u64::from(n) * u64::from(mesh.index_count / 3);
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: indexed.add(&mesh, flags, n, two_sided, has_discard),
                flags,
                dag: mesh.dag.is_some(),
                wind: if page.wind { wind } else { None },
                paired: false,
            };
            blocks.push(blocks::Block {
                page,
                binding,
                resolved,
            });
        }
        let hlod_complete = blocks.len() == frame.pages.len();

        // 1b. Process HLOD prewarm requests (UE 5.10 ScreenPixels + VTRequestedPixels prefetch).
        // Deduplicate VT prefetch requests by dense material slot so 1,100+ prewarm pages sharing
        // ~100 materials issue one `prefetch_for_pixels` per unique material at its max requested px.
        let mut prewarm_vt_px: Vec<f32> = Vec::new();
        let mut prewarm_vt_slots: Vec<u32> = Vec::new();
        for (idx, page) in frame.prewarm.iter().enumerate() {
            let Some(mesh) = self.resolve_mesh_l1(page.mesh, page.policy, assets)? else {
                continue;
            };
            let mat_slot = self.resolve_base_material_l1(page.material, assets)?;
            self.world.resident_page_frame_mark[page.id as usize] = true;
            let (screen_px, vt_requested_pixels) = frame
                .prewarm_sizing
                .get(idx)
                .copied()
                .unwrap_or((256.0, 512.0));
            if let Some(dag) = mesh.dag {
                let delta = (page.center - cam_wp).as_vec3();
                let base = if delta.dot(forward) + page.radius > 0. {
                    focal_px * page.max_scale / (delta.length() - page.radius).max(0.25)
                } else {
                    0.0
                };
                let warm_ppu = screen_px / (2.0 * page.radius.max(0.5));
                self.world.geom_streaming.hint_view(dag, base.max(warm_ppu));
            }
            if mat_slot != 0 && vt_requested_pixels > 0.0 {
                let s = mat_slot as usize;
                if s >= prewarm_vt_px.len() {
                    prewarm_vt_px.resize(s + 1, 0.0);
                }
                if prewarm_vt_px[s] == 0.0 {
                    prewarm_vt_slots.push(mat_slot);
                }
                if vt_requested_pixels > prewarm_vt_px[s] {
                    prewarm_vt_px[s] = vt_requested_pixels;
                }
            }
            stats.warmed_pages += 1;
        }
        for mat_slot in prewarm_vt_slots {
            let vt_px = prewarm_vt_px[mat_slot as usize];
            if let Some(textures) = self.world.surfaces.textures_for_slot(mat_slot).copied() {
                for (tex_id, usage) in textures {
                    if tex_id.is_valid() {
                        self.world.vt.prefetch_for_pixels(tex_id, usage, vt_px);
                    }
                }
            }
        }

        // Diff HLOD page residency bits against the previous frame so RT transmits only
        // delta `(entered, exited)` IDs instead of cloning 15,000 IDs every frame.
        self.world.resident_static_entered.clear();
        self.world.resident_static_exited.clear();
        for (id, (prev, &curr)) in self
            .world
            .resident_page_bits
            .iter_mut()
            .zip(self.world.resident_page_frame_mark.iter())
            .enumerate()
        {
            if *prev != curr {
                *prev = curr;
                if curr {
                    self.world.resident_static_entered.push(id as u32);
                } else {
                    self.world.resident_static_exited.push(id as u32);
                }
            }
        }

        // 2. Bind zero-entity `FastGeoStaticCluster` pages directly into the persistent `Blocks`
        //    pool (O(1) cached resolve + slot persistence across frames).
        for page in &frame.fast_geo_pages {
            let (mesh, material, two_sided, has_discard, resolved) = if let Some((m, mat, ts, hd)) =
                self.world.instances.blocks.lookup_cached(
                    page,
                    self.world.mesh_edits,
                    self.world.surfaces.pool_edits,
                ) {
                self.touch_mesh_slot(m.mesh_idx);
                self.world.surfaces.touch_slot(mat);
                (m, mat, ts, hd, None)
            } else {
                let Some(mesh) = self.resolve_mesh_l1(page.mesh, page.policy, assets)? else {
                    continue;
                };
                let material = self.resolve_base_material_l1(page.material, assets)?;
                let two_sided = mesh.dag.is_none()
                    && (!mesh.backface_cullable
                        || self.world.surfaces.is_double_sided(material)
                        || page.has_mirrored_rows());
                let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(material);
                let res = blocks::CachedResolve {
                    mesh_edits: self.world.mesh_edits,
                    surface_edits: self.world.surfaces.pool_edits,
                    mesh,
                    material,
                    two_sided,
                    has_discard,
                };
                (mesh, material, two_sided, has_discard, Some(res))
            };
            let n = page.rows.len() as u32;
            stats.pages += 1;
            stats.rows += n;
            let flags = draw_flags(page.cast_shadow, page.far_shadow, page.wind);
            if mesh.dag.is_some() {
                dag_inst_cnt += n;
                max_bvh_depth = max_bvh_depth.max(mesh.bvh_depth);
            } else {
                stats.indexed_rows += n;
            }
            if page.wind {
                skeletal_foliage_cnt += n;
            }
            tri_sum += u64::from(n) * u64::from(mesh.index_count / 3);
            let binding = blocks::Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: indexed.add(&mesh, flags, n, two_sided, has_discard),
                flags,
                dag: mesh.dag.is_some(),
                wind: if page.wind { wind } else { None },
                paired: false,
            };
            blocks.push(blocks::Block {
                page,
                binding,
                resolved,
            });
        }

        // Give tree-cut replacements first claim on the shared overlap budget.
        // When a cold page is absent, target indices no longer match the slots.
        let complete = hlod_complete;
        let prepared_len = self.world.sync_entities.len();
        for masks in [&frame.overlap, &frame.boundary].into_iter().flatten() {
            let capacity = Self::MAX_INSTANCES.saturating_sub(prepared_len + stats.rows as usize);
            let extra = if complete {
                self.stage_overlap(masks, &mut blocks, &mut indexed, assets, capacity, wind)?
            } else {
                None
            };
            if let Some(extra) = extra {
                let rows = extra.dag_rows + extra.indexed_rows;
                stats.transition_rows += rows;
                stats.rows += rows;
                stats.indexed_rows += extra.indexed_rows;
                dag_inst_cnt += extra.dag_rows;
                max_bvh_depth = max_bvh_depth.max(extra.depth);
                tri_sum += extra.triangles;
            } else {
                stats.skipped_transitions = 1;
            }
        }
        let total = prepared_len + stats.rows as usize;
        anyhow::ensure!(
            total <= Self::MAX_INSTANCES,
            "frame needs {total} GPU instances, capacity is {}",
            Self::MAX_INSTANCES
        );
        {
            let world = &mut self.world;
            world.instances.assign(
                world.sync_entities.iter().copied(),
                Self::MAX_INSTANCES,
            )?;
            std::mem::swap(&mut world.instances.motion, &mut world.sync_motion);
        }
        indexed.finish(&mut self.world.draw_batches, &mut self.world.instances.groups)?;
        let force_full = self.world.force_full_instance_sync;
        {
            let world = &mut self.world;
            let cache = &mut world.instances;
            cache.ensure_previous_len(Self::MAX_INSTANCES);
            let dirty_patches = &mut cache.patches;
            let patch_tracker = &mut cache.patch_tracker;

            for (&(is_dag, inst), &slot_idx) in world.sync_rows.iter().zip(&cache.slots) {
                let s_usize = slot_idx as usize;
                if is_dag {
                    cache.dag.add(slot_idx, &inst);
                }
                if force_full || cache.previous[s_usize] != inst {
                    cache.previous[s_usize] = inst;
                    patch_tracker.push(dirty_patches, slot_idx, inst);
                }
            }
        }
        let cache = &mut self.world.instances;

        blocks::sync(cache, &blocks, scene_origin, force_full, &mut stats);
        self.world.static_blocks = stats;
        let dirty_patches = &self.world.instances.patches;
        let dynamic_prev_models = &self.world.instances.motion;

        // Maintain hierarchical 8×8×8 `SpatialHashSceneIndex` incrementally in O(dirty_patches)
        // (clearing only on origin rebase / full sync) and feed frustum-culled `.ndag` prefetch.
        if force_full {
            self.world.spatial_culling.clear();
        }
        for patch in dirty_patches {
            let bs = patch.inst.bounds_sphere;
            if bs[3] >= 0.0 {
                self.world.spatial_culling.upsert(
                    patch.dst_slot,
                    glam::Vec3::new(bs[0], bs[1], bs[2]),
                    bs[3],
                );
            } else {
                self.world.spatial_culling.remove(patch.dst_slot);
            }
        }
        if periodic_hint {
            let cam_rel_origin = (cam_wp - scene_origin).as_vec3();
            let vp_scene = snapshot.camera.proj_matrix_unjittered()
                * snapshot.camera.view_matrix()
                * glam::Mat4::from_translation(-cam_rel_origin);
            // View 0: primary frustum; View 1: 360-degree near-field (< 40m) sphere AABB so
            // off-frustum nearby assets prefetch medium/fine triangle pages for shadows & reflections.
            let near_half = glam::Vec3::splat(40.0);
            let visible = self.world.spatial_culling.cull_multi_view(&[
                CullViewFrustum::from_view_proj(vp_scene, 0),
                CullViewFrustum::from_aabb(
                    cam_rel_origin - near_half,
                    cam_rel_origin + near_half,
                    1,
                ),
            ]);
            for item in visible {
                let Some(chunk) = self.world.spatial_culling.chunk(item.chunk_id) else {
                    continue;
                };
                let in_primary = (item.active_view_mask & 1) != 0;
                let weight = if in_primary { 1.0 } else { 0.35 };
                for &slot_idx in &chunk.instances {
                    let Some(inst) = self.world.instances.previous.get(slot_idx as usize) else {
                        continue;
                    };
                    let bs = inst.bounds_sphere;
                    if bs[3] < 0.0 {
                        continue;
                    }
                    let Some(dag) = self
                        .world
                        .mesh_dag_handles
                        .get(inst.mesh_idx() as usize)
                        .and_then(|o| *o)
                    else {
                        continue;
                    };
                    let delta = glam::Vec3::new(bs[0], bs[1], bs[2]) - cam_rel_origin;
                    let dist = (delta.length() - bs[3]).max(0.25);
                    if !in_primary && dist > 40.0 {
                        continue;
                    }
                    let sx2 = inst.model_row0[0] * inst.model_row0[0]
                        + inst.model_row1[0] * inst.model_row1[0]
                        + inst.model_row2[0] * inst.model_row2[0];
                    let sy2 = inst.model_row0[1] * inst.model_row0[1]
                        + inst.model_row1[1] * inst.model_row1[1]
                        + inst.model_row2[1] * inst.model_row2[1];
                    let sz2 = inst.model_row0[2] * inst.model_row0[2]
                        + inst.model_row1[2] * inst.model_row1[2]
                        + inst.model_row2[2] * inst.model_row2[2];
                    let scale = sx2.max(sy2).max(sz2).sqrt();
                    self.world
                        .geom_streaming
                        .hint_view(dag, focal_px * weight * scale / dist);
                }
            }
        }
        self.world.force_full_instance_sync = false;

        self.world.active_instance_count = total as u32;
        self.world.active_dyn_span = self.world.instances.dyn_high_water as u32;
        self.world.active_static_low = self.world.instances.blocks.static_low_water() as u32;
        self.world.active_dag_instance_count = dag_inst_cnt;
        self.world.active_assembly_instance_count = asm_inst_cnt;
        self.world.active_skeletal_foliage_count = skeletal_foliage_cnt;
        self.world.max_scene_bvh_depth = max_bvh_depth.max(1);
        self.world.dirty_patch_count = dirty_patches.len() as u32;

        // Collect traditional indexed RVT writer draws ONLY when the scene has active RVT volumes.
        if snapshot
            .extensions
            .get::<crate::RvtFramePacket>()
            .is_some_and(|rvt| !rvt.is_empty())
        {
            let mut writers = Vec::new();
            let dyn_end =
                (self.world.active_dyn_span as usize).min(self.world.instances.previous.len());
            let st_start =
                (self.world.active_static_low as usize).min(self.world.instances.previous.len());
            for (slot_idx, inst) in self.world.instances.previous[..dyn_end]
                .iter()
                .enumerate()
                .chain(
                    self.world.instances.previous[st_start..]
                        .iter()
                        .enumerate()
                        .map(|(off, i)| (st_start + off, i)),
                )
            {
                let bs = inst.bounds_sphere;
                if bs[3] < 0.0 || !self.world.surfaces.is_rvt_writer(inst.material_idx()) {
                    continue;
                }
                if let Some(&(index_buffer, index_type, index_count)) = self
                    .world
                    .mesh_index_info
                    .get(inst.mesh_idx() as usize)
                    .and_then(|o| o.as_ref())
                {
                    writers.push(crate::RvtWriterDraw {
                        instance_slot: slot_idx as u32,
                        index_buffer,
                        index_type,
                        index_count,
                        world_center_xz: [
                            scene_origin.x + f64::from(bs[0]),
                            scene_origin.z + f64::from(bs[2]),
                        ],
                        world_radius: bs[3],
                    });
                }
            }
            self.world.rvt.set_writers(writers);
        } else if !self.world.rvt.writers().is_empty() {
            self.world.rvt.set_writers(Vec::new());
        }

        // Culling atomically increments per-batch instance counts from zero.
        self.world
            .instances
            .indirect
            .extend(
                self.world
                    .draw_batches
                    .iter()
                    .map(|b| DrawIndexedIndirectCmd {
                        index_count: b.index_count,
                        instance_count: 0,
                        first_index: 0,
                        vertex_offset: 0,
                        first_instance: 0,
                    }),
            );

        let indexed = self
            .world
            .draw_batches
            .iter()
            .map(|b| u64::from(b.index_count / 3) * u64::from(b.instance_count))
            .sum::<u64>();
        self.world.candidate_triangles = crate::streaming::TriangleCandidates {
            indexed,
            clustered: tri_sum - indexed,
        };

        let (slots, dag_ver) = self.world.instances.dag.finish_with_version();
        debug_assert_eq!(slots.len(), dag_inst_cnt as usize);
        if !slots.is_empty() && self.slots.dag_slot_version[slot] != dag_ver {
            self.slots.frame_bufs[slot]
                .dag_indices_buf
                .write_mapped(0, bytemuck::cast_slice(slots))?;
            self.slots.dag_slot_version[slot] = dag_ver;
        }
        if !self.world.instances.patches.is_empty() {
            let bytes = bytemuck::cast_slice(&self.world.instances.patches);
            let retire_tl = self
                .shared
                .device
                .graphics_timeline_value
                .load(std::sync::atomic::Ordering::Acquire);
            self.slots.frame_bufs[slot].ensure_dirty_patches_capacity(
                &self.shared.device,
                &self.shared.deletions,
                retire_tl,
                slot,
                bytes.len() as u64,
            )?;
            self.slots.frame_bufs[slot]
                .dirty_patches_buf
                .write_mapped(0, bytes)?;
        }
        if !dynamic_prev_models.is_empty() {
            self.slots.frame_bufs[slot]
                .prev_models_buf
                .write_mapped(0, bytemuck::cast_slice(dynamic_prev_models))?;
        }
        let init_indirect = &self.world.instances.indirect;
        if !init_indirect.is_empty() {
            if self.slots.cached_groups != self.world.instances.groups {
                self.slots.cached_groups.clear();
                self.slots
                    .cached_groups
                    .extend_from_slice(&self.world.instances.groups);
                self.slots.draw_groups_version =
                    self.slots.draw_groups_version.wrapping_add(1).max(1);
            }
            if self.slots.draw_groups_slot_version[slot] != self.slots.draw_groups_version {
                self.slots.frame_bufs[slot]
                    .draw_groups_buf
                    .write_mapped(0, bytemuck::cast_slice(&self.slots.cached_groups))?;
                self.slots.draw_groups_slot_version[slot] = self.slots.draw_groups_version;
            }
            let ind_changed = self.slots.cached_init_indirect.len() != init_indirect.len()
                || self
                    .slots
                    .cached_init_indirect
                    .iter()
                    .zip(init_indirect.iter())
                    .any(|(a, b)| a.index_count != b.index_count);
            if ind_changed {
                self.slots.cached_init_indirect.clear();
                self.slots
                    .cached_init_indirect
                    .extend_from_slice(init_indirect);
                self.slots.indirect_template_version =
                    self.slots.indirect_template_version.wrapping_add(1).max(1);
            }
            if self.slots.indirect_slot_version[slot] != self.slots.indirect_template_version {
                self.slots.frame_bufs[slot]
                    .indirect_template_buf
                    .write_mapped(0, bytemuck::cast_slice(&self.slots.cached_init_indirect))?;
                self.slots.indirect_slot_version[slot] = self.slots.indirect_template_version;
            }
        }
        Ok(())
    }
}
