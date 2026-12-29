//! Sort character draws before other instances, preserving all per-instance motion and shading.
use super::KhrBlasPool;
use crate::ray_scene::surfaces::{Blas, Surface};
use crate::ray_scene::{RayInput, RayScene, is_valid_affine};
use crate::{RenderItem, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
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

fn previous_model(item: RenderItem<'_>, origin: glam::DVec3, model: Mat4) -> Mat4 {
    if item.motion_valid() {
        item.previous_model_at(origin)
    } else {
        model
    }
}

struct AssemblyFrame<'a> {
    device: &'a Arc<VulkanDevice>,
    assets: &'a AssetRegistry,
    matrices: &'a [Mat4],
    uploaded: usize,
    cache: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)>,
}

impl AssemblyFrame<'_> {
    fn emit(
        &mut self,
        scene: &mut RayScene,
        item: RenderItem<'_>,
        model: Mat4,
        input: &mut RayInput<'_>,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<()> {
        let asm_id = item.geometry().assembly;
        let assembly = if let Some((_, cached)) = self.cache.iter().find(|(cid, _)| *cid == asm_id)
        {
            cached.clone()
        } else {
            let fetched = self
                .assets
                .get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id));
            if self.cache.len() < 64 {
                self.cache.push((asm_id, fetched.clone()));
            }
            fetched
        };
        let Some(assembly) = assembly else {
            return Ok(());
        };
        let has_skin = item.skin().count > 0;
        let is_dynamic = item.dynamic() || has_skin;
        let prev_m = if is_dynamic {
            previous_model(item, input.scene_origin, model)
        } else {
            model
        };
        let model_ok = !has_skin && is_valid_affine(model);
        let tint = item.surface().tint;
        let casts = item.geometry().cast_shadow;
        let skin = item.skin();
        let prev_b = if item.motion_valid()
            && skin.previous.saturating_add(skin.count) as usize <= self.uploaded
        {
            skin.previous
        } else {
            skin.offset
        };
        for p in &assembly.placements {
            let Some(part) = assembly.parts.get(p.part_index as usize) else {
                continue;
            };
            let id = part.mesh.id;
            if !id.is_valid() {
                continue;
            }
            let (part_model, part_prev) = if !has_skin && p.local_transform == Mat4::IDENTITY {
                if !model_ok {
                    continue;
                }
                (model, prev_m)
            } else {
                let bone = |base: u32| {
                    if p.bone_index >= item.skin().count {
                        return Mat4::IDENTITY;
                    }
                    self.matrices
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
            let mesh = self.assets.get(AssetHandle::<MeshAsset>::new(id));
            scene.touched.insert(id, scene.epoch);
            let mat = scene.static_emit_cache.lookup_material(
                scene.prepare_epoch,
                part.material.id,
                input.materials,
            );
            let Some(blas) = scene.khr_pool.ensure_static_or_ndag(
                self.device,
                id,
                mesh.as_deref(),
                (input.asset_dag_id.get(&id).copied(), input.geom_streaming),
                !mat.cutout,
                builds,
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
                scene
                    .persistent
                    .emit_dynamic_animated(part_model, part_prev, blas, surface);
            } else {
                scene.persistent.emit_dynamic(part_model, blas, surface);
            }
        }

        Ok(())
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
        let mut assemblies = AssemblyFrame {
            device: d,
            assets,
            matrices,
            uploaded,
            cache: Vec::new(),
        };
        self.persistent.begin_frame(origin);
        let draws = self
            .khr_pool
            .ordered_draws(snapshot, assets, input, &matrices[..uploaded]);
        for draw in draws {
            let item = draw.item;
            let model = item.model_at(origin);
            let Some(mesh) = draw.mesh else {
                assemblies.emit(self, item, model, input, builds)?;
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
