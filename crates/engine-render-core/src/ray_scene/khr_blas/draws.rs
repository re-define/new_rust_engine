//! Sort character draws before other instances, preserving all per-instance motion and shading.
use super::KhrBlasPool;
use crate::ray_scene::assembly::{AssemblyCache, AssemblyExpandCtx, previous_model};
use crate::ray_scene::surfaces::{Blas, Surface};
use crate::ray_scene::{RayInput, RayScene, is_valid_affine};
use crate::{RenderItem, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset};
use engine_core::AssetHandle;
use engine_rhi_vulkan::{VulkanDevice, mega::AccelerationBuild};
use glam::Mat4;
use std::sync::Arc;

struct MeshDraw<'a> {
    mesh: Arc<MeshAsset>,
    surface: Surface,
    palette: Option<&'a [Mat4]>,
    cached: Option<Blas>,
}

struct Draw<'a> {
    item: RenderItem<'a>,
    character: bool,
    distance_sq: f32,
    mesh: Option<MeshDraw<'a>>,
}

impl KhrBlasPool {
    fn ordered_draws<'a>(
        &mut self,
        snapshot: &'a RenderSnapshot,
        assets: &AssetRegistry,
        input: &RayInput<'_>,
        matrices: &'a [Mat4],
    ) -> Vec<Draw<'a>> {
        self.poses.begin(input.frame_slot);
        let camera = (snapshot.camera.world_pos - input.scene_origin).as_vec3();
        let mut draws = Vec::new();
        for item in snapshot.scene.instances() {
            let model = item.model_at(input.scene_origin);
            let character = item.skin().count > 0 && !item.geometry().wind;
            let mesh = if item.geometry().assembly.is_valid() {
                None
            } else {
                let id = item.geometry().mesh.id;
                if !id.is_valid() || !is_valid_affine(model) {
                    continue;
                }
                let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                    continue;
                };
                let material = (input.materials)(item.surface().material);
                let palette = if character
                    && !mesh.joints.is_empty()
                    && mesh.joints.len() == mesh.positions.len()
                    && mesh.weights.len() == mesh.positions.len()
                {
                    let start = item.skin().offset as usize;
                    matrices.get(start..start + item.skin().count as usize)
                } else {
                    None
                };
                if palette.is_some() && mesh.indices.len() < 3 {
                    continue;
                }
                let cached = palette.and_then(|p| self.poses.mark(id, !material.cutout, p));
                Some(MeshDraw {
                    mesh,
                    palette,
                    cached,
                    surface: Surface {
                        material,
                        tint: pack_unorm8x4(item.surface().tint),
                        casts: item.geometry().cast_shadow,
                    },
                })
            };
            draws.push(Draw {
                item,
                character,
                distance_sq: (model.w_axis.truncate() - camera).length_squared(),
                mesh,
            });
        }
        // All hits are now marked, including those sorted behind nearer cache misses.
        self.poses.recycle();
        draws.sort_unstable_by(|a, b| {
            b.character
                .cmp(&a.character)
                .then_with(|| a.distance_sq.total_cmp(&b.distance_sq))
        });
        draws
    }
}

impl RayScene {
    pub(super) fn emit_khr_instances(
        &mut self,
        d: &Arc<VulkanDevice>,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: &mut RayInput<'_>,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<()> {
        let origin = input.scene_origin;
        let matrices = &snapshot.scene.skin_matrices;
        let uploaded = matrices.len().min(crate::GpuSceneCache::MAX_SKIN_MATRICES);
        let asm_ctx = AssemblyExpandCtx {
            assets,
            origin,
            matrices,
            uploaded,
        };
        let mut asm_cache = AssemblyCache::new();
        self.persistent.begin_frame(origin);
        let draws = self
            .khr_pool
            .ordered_draws(snapshot, assets, input, &matrices[..uploaded]);
        for draw in draws {
            let item = draw.item;
            let model = item.model_at(origin);
            let Some(mesh) = draw.mesh else {
                asm_cache.try_for_each_part(&asm_ctx, item, model, |part| -> Result<()> {
                    let mesh = assets.get(AssetHandle::<MeshAsset>::new(part.mesh_id));
                    self.touched.insert(part.mesh_id, self.epoch);
                    let mat = self.static_emit_cache.lookup_material(
                        self.prepare_epoch,
                        part.material_id,
                        input.materials,
                    );
                    let Some(blas) = self.khr_pool.ensure_static_or_ndag(
                        d,
                        part.mesh_id,
                        mesh.as_deref(),
                        (
                            input.asset_dag_id.get(&part.mesh_id).copied(),
                            input.geom_streaming,
                        ),
                        !mat.cutout,
                        builds,
                    )?
                    else {
                        return Ok(());
                    };
                    let surface = Surface {
                        material: mat,
                        tint: part.tint,
                        casts: part.casts,
                    };
                    if part.is_dynamic {
                        self.persistent.emit_dynamic_animated(
                            part.model,
                            part.previous,
                            blas,
                            surface,
                        );
                    } else {
                        self.persistent.emit_dynamic(part.model, blas, surface);
                    }
                    Ok(())
                })?;
                continue;
            };
            let id = item.geometry().mesh.id;
            self.touched.insert(id, self.epoch);
            let opaque = !mesh.surface.material.cutout;
            let blas = if let Some(blas) = mesh.cached {
                blas
            } else if let Some(palette) = mesh.palette {
                self.khr_pool
                    .poses
                    .resolve(d, id, &mesh.mesh, opaque, palette, builds)?
            } else {
                let Some(blas) = self.khr_pool.ensure_static_or_ndag(
                    d,
                    id,
                    Some(&mesh.mesh),
                    (input.asset_dag_id.get(&id).copied(), input.geom_streaming),
                    opaque,
                    builds,
                )?
                else {
                    continue;
                };
                blas
            };
            if item.dynamic() || mesh.palette.is_some() {
                self.persistent.emit_dynamic_animated(
                    model,
                    previous_model(item, origin, model),
                    blas,
                    mesh.surface,
                );
            } else {
                self.persistent.emit_dynamic(model, blas, mesh.surface);
            }
        }
        self.khr_pool.poses.finish();
        Ok(())
    }
}
