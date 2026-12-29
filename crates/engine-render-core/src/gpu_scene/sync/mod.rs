//! Per-frame GPU instance synchronization, dirty-patch scatter, and spatial index updates.

mod batches;
mod finalize;
mod static_blocks;

use super::batches::IndexedBatches;
use super::*;

struct StaticBindings<'a> {
    frame: &'a engine_assets::StaticFrame,
    assets: &'a AssetRegistry,
    /// Consumed on the first miss. A fully resident cut needs no second page walk.
    pending: Option<&'a engine_jobs::WorkerPool>,
}

pub(super) struct CachedSharedGroup {
    pub(super) mesh: MeshDrawInfo,
    pub(super) flags: u32,
    pub(super) count: u32,
    pub(super) two_sided: bool,
    pub(super) has_discard: bool,
}

pub(super) struct CachedSharedPage {
    pub(super) weak: std::sync::Weak<crate::snapshot::RenderColumns>,
    pub(super) mesh_edits: u64,
    pub(super) surface_edits: u32,
    pub(super) assembly_edits: u64,
    pub(super) scene_origin: glam::DVec3,
    pub(super) last_used_frame: u64,
    pub(super) skeletal_foliage_cnt: u32,
    pub(super) dag_inst_cnt: u32,
    pub(super) asm_inst_cnt: u32,
    pub(super) max_bvh_depth: u32,
    pub(super) tri_sum: u64,
    pub(super) any_skin: bool,
    pub(super) touched_meshes: Vec<u32>,
    pub(super) touched_materials: Vec<u32>,
    pub(super) touched_assemblies: Vec<AssetId>,
    pub(super) indexed_groups: Vec<CachedSharedGroup>,
    pub(super) entities: Vec<engine_core::EntityId>,
    pub(super) rows: Vec<(bool, GpuDrawInstance)>,
    pub(super) skins: Vec<crate::RenderSkin>,
}

pub(super) struct SyncContext {
    pub(super) cam_wp: glam::DVec3,
    pub(super) scene_origin: glam::DVec3,
    pub(super) forward: glam::Vec3,
    pub(super) focal_px: f32,
    pub(super) uploaded_skin_count: usize,
}

pub(super) struct SyncAccum {
    pub(super) indexed: IndexedBatches,
    pub(super) skeletal_foliage_cnt: u32,
    pub(super) dag_inst_cnt: u32,
    pub(super) asm_inst_cnt: u32,
    pub(super) max_bvh_depth: u32,
    pub(super) tri_sum: u64,
}

impl SyncAccum {
    fn new() -> Self {
        Self {
            indexed: IndexedBatches::default(),
            skeletal_foliage_cnt: 0,
            dag_inst_cnt: 0,
            asm_inst_cnt: 0,
            max_bvh_depth: 1,
            tri_sum: 0,
        }
    }
}

#[inline]
pub(super) fn resolve_skin_slice(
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
    pub(super) fn touch_mesh_slot(&mut self, mesh_idx: u32) {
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
        bindings: &mut StaticBindings<'_>,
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
        if let Some(workers) = bindings.pending
            && !self.world.meshes.contains_key(&upload::mesh_key(
                id,
                policy,
                self.shared.device.supports_mesh_shader,
            ))
        {
            bindings.pending = None;
            self.prepare_static_meshes(bindings.frame, bindings.assets, workers)?;
        }
        let Some(info) = self.ensure_mesh_uploaded(id, policy, bindings.assets)? else {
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
    pub(super) fn resolve_base_material_l1(
        &mut self,
        base: AssetId,
        assets: &AssetRegistry,
    ) -> Result<u32> {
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
        workers: &engine_jobs::WorkerPool,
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
        let ctx = SyncContext {
            cam_wp,
            scene_origin: self.world.scene_origin,
            forward: (snapshot.camera.target - cam_wp)
                .normalize_or_zero()
                .as_vec3(),
            focal_px: 0.5 * snapshot.camera.height as f32 / (0.5 * snapshot.camera.fov_y_rad).tan(),
            uploaded_skin_count: snapshot
                .scene
                .skin_matrices
                .len()
                .min(Self::MAX_SKIN_MATRICES),
        };
        let entity_cap = snapshot.scene.entity_instance_count();
        self.world.sync_entities.clear();
        self.world.sync_entities.reserve(entity_cap);
        self.world.sync_rows.clear();
        self.world.sync_rows.reserve(entity_cap);
        self.world.sync_motion.clear();

        let mut acc = SyncAccum::new();
        self.sync_entity_batches(&ctx, snapshot, assets, &mut acc)?;

        let periodic_hint =
            self.world.force_full_instance_sync || snapshot.time.frame_id.is_multiple_of(32);
        let (blocks, mut stats) =
            self.bind_static_blocks(&ctx, snapshot, assets, workers, &mut acc)?;

        let total = self.world.sync_entities.len() + stats.rows as usize;
        anyhow::ensure!(
            total <= Self::MAX_INSTANCES,
            "frame needs {total} GPU instances, capacity is {}",
            Self::MAX_INSTANCES
        );
        {
            let world = &mut self.world;
            world
                .instances
                .assign(world.sync_entities.iter().copied(), Self::MAX_INSTANCES)?;
            std::mem::swap(&mut world.instances.motion, &mut world.sync_motion);
        }
        acc.indexed.finish(
            &mut self.world.draw_batches,
            &mut self.world.instances.groups,
        )?;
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
        blocks::sync(
            &mut self.world.instances,
            &blocks,
            ctx.scene_origin,
            force_full,
            &mut stats,
        );
        self.world.static_blocks = stats;

        self.update_spatial_culling_and_prefetch(&ctx, snapshot, force_full, periodic_hint);
        self.world.force_full_instance_sync = false;

        self.world.active_instance_count = total as u32;
        self.world.active_dyn_span = self.world.instances.dyn_high_water as u32;
        self.world.active_static_low = self.world.instances.blocks.static_low_water() as u32;
        self.world.active_dag_instance_count = acc.dag_inst_cnt;
        self.world.active_assembly_instance_count = acc.asm_inst_cnt;
        self.world.active_skeletal_foliage_count = acc.skeletal_foliage_cnt;
        self.world.max_scene_bvh_depth = acc.max_bvh_depth.max(1);
        self.world.dirty_patch_count = self.world.instances.patches.len() as u32;

        self.collect_rvt_writers(snapshot, ctx.scene_origin);
        self.upload_instance_buffers(slot, acc.dag_inst_cnt, acc.tri_sum)
    }
}
