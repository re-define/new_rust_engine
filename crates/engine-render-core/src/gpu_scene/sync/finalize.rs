//! Spatial culling index sync, RVT writer collection, and per-slot host-mapped buffer uploads.

use super::SyncContext;
use crate::gpu_scene::*;

impl GpuSceneCache {
    pub(super) fn update_spatial_culling_and_prefetch(
        &mut self,
        ctx: &SyncContext,
        snapshot: &RenderSnapshot,
        force_full: bool,
        periodic_hint: bool,
    ) {
        if force_full {
            self.world.spatial_culling.clear();
        }
        for patch in &self.world.instances.patches {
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
        if !periodic_hint {
            return;
        }
        let cam_rel_origin = (ctx.cam_wp - ctx.scene_origin).as_vec3();
        let vp_scene = snapshot.camera.proj_matrix_unjittered()
            * snapshot.camera.view_matrix()
            * glam::Mat4::from_translation(-cam_rel_origin);
        // View 0: primary frustum; View 1: 360-degree near-field (< 40m) sphere AABB so
        // off-frustum nearby assets prefetch medium/fine triangle pages for shadows & reflections.
        let near_half = glam::Vec3::splat(40.0);
        let visible = self.world.spatial_culling.cull_multi_view(&[
            CullViewFrustum::from_view_proj(vp_scene, 0),
            CullViewFrustum::from_aabb(cam_rel_origin - near_half, cam_rel_origin + near_half, 1),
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
                    .hint_view(dag, ctx.focal_px * weight * scale / dist);
            }
        }
    }

    pub(super) fn collect_rvt_writers(
        &mut self,
        snapshot: &RenderSnapshot,
        scene_origin: glam::DVec3,
    ) {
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
    }

    pub(super) fn upload_instance_buffers(
        &mut self,
        slot: usize,
        dag_inst_cnt: u32,
        tri_sum: u64,
    ) -> Result<()> {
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
        if !self.world.instances.motion.is_empty() {
            self.slots.frame_bufs[slot].prev_models_buf.write_mapped(
                0,
                bytemuck::cast_slice(&self.world.instances.motion),
            )?;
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
