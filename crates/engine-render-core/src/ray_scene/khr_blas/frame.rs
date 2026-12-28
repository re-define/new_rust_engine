//! Standard vendor-agnostic Vulkan KHR triangle BLAS + persistent TLAS frame preparation.

use super::skin_mesh_positions;
use crate::ray_scene::surfaces::Surface;
use crate::ray_scene::{RayInput, RayScene, is_valid_affine};
use crate::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderSnapshot, snapshot::pack_unorm8x4,
};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::ResourceSiteDesc;
use engine_rhi_vulkan::{
    MAX_FRAMES_IN_FLIGHT, VulkanDevice,
    mega::{BuildResources, RayTopLevel},
};
use glam::Mat4;
use std::collections::HashMap;
use std::sync::Arc;

impl RayScene {
    /// Standard Vulkan KHR triangle BLAS + TLAS path for GPUs without
    /// `VK_NV_cluster_acceleration_structure` (AMD RDNA2/3/4, Intel Arc, RTX 20/30).
    pub(crate) fn prepare_standard_khr(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        self.prepare_epoch = self.prepare_epoch.wrapping_add(1).max(1);
        let prep_epoch = self.prepare_epoch;
        if self.touch_l1.len() != 4096 {
            self.touch_l1.resize(4096, (0, AssetId::INVALID));
        }
        self.static_emit_cache.ensure_sized();

        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let refit_source = self
            .last_tlas_slot
            .and_then(|prev| self.slots[prev].top.as_ref().and_then(|t| t.refit_source()));
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();

        let origin = input.scene_origin;
        let geom = input.geom_streaming;
        let asset_dag_id = input.asset_dag_id;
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

        let mut blas_builds = Vec::new();
        let mut skinned_scratch = Vec::new();
        let mut asm_cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)> = Vec::new();

        self.persistent.begin_frame(origin);

        let cam_in_origin = (snapshot.camera.world_pos - origin).as_vec3();
        let mut ordered_items: Vec<_> = snapshot.scene.instances().collect();
        ordered_items.sort_unstable_by(|a, b| {
            let a_char = a.skin().count > 0 && !a.geometry().wind;
            let b_char = b.skin().count > 0 && !b.geometry().wind;
            let da = (a.model_at(origin).w_axis.truncate() - cam_in_origin).length_squared();
            let db = (b.model_at(origin).w_axis.truncate() - cam_in_origin).length_squared();
            b_char.cmp(&a_char).then_with(|| da.total_cmp(&db))
        });

        for item in ordered_items {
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
                let Some(assembly) = assembly else {
                    continue;
                };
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
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    self.touched.insert(id, self.epoch);
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        part.material.id,
                        input.materials,
                    );
                    let Some(blas) = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (asset_dag_id.get(&id).copied(), geom),
                        !mat.cutout,
                        &mut blas_builds,
                    )?
                    else {
                        continue;
                    };
                    let surface = Surface {
                        material: mat,
                        tint: pack_unorm8x4(std::array::from_fn(|i| tint[i] * p.tint[i])),
                        casts,
                    };
                    if is_dynamic {
                        self.persistent
                            .emit_dynamic_animated(part_model, part_prev, blas, surface);
                    } else {
                        self.persistent.emit_dynamic(part_model, blas, surface);
                    }
                }
                continue;
            }

            let id = item.geometry().mesh.id;
            if !id.is_valid() || !is_valid_affine(model) {
                continue;
            }
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                continue;
            };
            self.touched.insert(id, self.epoch);
            let mat = (input.materials)(item.surface().material);
            let surface = Surface {
                material: mat,
                tint: pack_unorm8x4(item.surface().tint),
                casts: item.geometry().cast_shadow,
            };

            let skin = item.skin();
            let is_skinned = skin.count > 0
                && !item.geometry().wind
                && (skin.offset as usize).saturating_add(skin.count as usize) <= uploaded
                && !mesh.joints.is_empty()
                && mesh.joints.len() == mesh.positions.len()
                && mesh.weights.len() == mesh.positions.len();

            let blas = if is_skinned {
                let start = skin.offset as usize;
                let palette = &matrices[start..start + skin.count as usize];
                skin_mesh_positions(&mesh, palette, &mut skinned_scratch);
                let Some(b) = self.khr_pool.ensure_or_refit_dynamic(
                    d,
                    (id, item.entity()),
                    self.epoch,
                    &skinned_scratch,
                    &mesh,
                    !mat.cutout,
                    &mut blas_builds,
                    input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
                    input.deletions,
                )?
                else {
                    continue;
                };
                b
            } else {
                let Some(b) = self.khr_pool.ensure_static_or_ndag(
                    d,
                    id,
                    Some(&mesh),
                    (asset_dag_id.get(&id).copied(), geom),
                    !mat.cutout,
                    &mut blas_builds,
                )?
                else {
                    continue;
                };
                b
            };

            if item.dynamic() || is_skinned {
                self.persistent.emit_dynamic_animated(
                    model,
                    previous_model(item),
                    blas,
                    surface,
                );
            } else {
                self.persistent.emit_dynamic(model, blas, surface);
            }
        }

        let blocks = &snapshot.scene.static_frame;
        for page in blocks.pages.iter().chain(&blocks.fast_geo_pages) {
            let id = page.mesh;
            let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
            let entry = self.touch_l1[idx];
            if entry.0 != prep_epoch || entry.1 != id {
                self.touch_l1[idx] = (prep_epoch, id);
                self.touched.insert(id, self.epoch);
                if !self.khr_pool.static_blas_map.contains_key(&id) {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(id));
                    let mat = self.static_emit_cache.lookup_material(
                        prep_epoch,
                        page.material,
                        input.materials,
                    );
                    let _ = self.khr_pool.ensure_static_or_ndag(
                        d,
                        id,
                        mesh.as_deref(),
                        (asset_dag_id.get(&id).copied(), geom),
                        !mat.cutout,
                        &mut blas_builds,
                    )?;
                }
            }
        }

        self.khr_pool.prune_stale_dynamic(
            self.epoch,
            input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64,
            input.deletions,
        );

        let empty_wind = HashMap::new();
        let (static_topology_changed, _) = self.persistent.sync_static_pages(
            blocks,
            &self.khr_pool.static_blas_map,
            &empty_wind,
            None,
            input.materials,
            input.surface_edits,
            prep_epoch,
            &mut self.static_emit_cache,
        )?;

        let had_builds = !blas_builds.is_empty();
        for build in blas_builds {
            rdg.add_system(
                "RaySceneBuildKhrBLAS",
                RdgQueue::AsyncCompute,
                vec![],
                vec![],
                GpuCommand::acceleration(build),
                true,
            );
        }

        let retire_tl = input.cur_tl + MAX_FRAMES_IN_FLIGHT as u64;
        self.dyn_stats = self.persistent.dyn_stats();
        let cam_in_origin = (snapshot.camera.world_pos - input.scene_origin).as_vec3();
        let prepared_gpu = self.persistent.flush_to_gpu(
            d,
            rdg,
            frame_slot,
            input.update_pipes,
            static_topology_changed,
            None,
            None,
            cam_in_origin,
        )?;
        self.bindings = prepared_gpu.bindings_bda;
        self.fixed_opaque = prepared_gpu.fixed_opaque;
        self.cutouts = if prepared_gpu.needs_coverage {
            prepared_gpu.bindings_bda
        } else {
            0
        };
        self.reads.push(prepared_gpu.bindings_handle);
        self.reads.extend(self.khr_pool.handles());
        if let Some(frame) = rdg.resources_mut() {
            let site = ResourceSiteDesc::new("RayScene", "KhrBlasPool", "Graphics");
            self.khr_pool.declare(frame, site)?;
        }
        if had_builds {
            self.khr_pool
                .retire_static_scratches(retire_tl, input.deletions);
        }

        let refit = prepared_gpu.can_refit.then_some(refit_source).flatten();
        let (build, _did_refit) = RayTopLevel::prepare_from_gpu_buffer(
            d,
            &mut slot.top,
            prepared_gpu.compact_tlas_bda,
            prepared_gpu.total_count,
            refit,
            retire_tl,
            input.deletions,
        )?;
        let compact_id = rdg.track_buffer(prepared_gpu.compact_tlas_handle);
        rdg.add_system(
            "RaySceneBuildKhrTLAS",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(compact_id, RdgBufferUsage::AccelerationInput)],
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.last_tlas_slot = Some(frame_slot);
        Ok(())
    }
}
