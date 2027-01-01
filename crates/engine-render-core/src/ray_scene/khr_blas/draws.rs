//! Sort character draws before other instances, preserving all per-instance motion and shading.
use super::KhrBlasPool;
use crate::ray_scene::assembly::{AssemblyCache, AssemblyExpandCtx, previous_model};
use crate::ray_scene::deformed_mega::{MAX_DEFORMED_VERTS, MAX_WIND_POSES};
use crate::ray_scene::surfaces::{Blas, Surface};
use crate::ray_scene::wind::{WindMap, WindRange, WindRequests};
use crate::ray_scene::{RayInput, RayScene, is_valid_affine};
use crate::{RenderItem, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use engine_assets::{AssetRegistry, MeshAsset};
use engine_core::AssetHandle;
use engine_rhi_vulkan::{VulkanDevice, mega::AccelerationBuild};
use glam::Mat4;
use std::sync::Arc;

pub(super) struct KhrWind {
    pub base: Option<u32>,
    pub poses: WindMap,
}

struct MeshDraw<'a> {
    mesh: Arc<MeshAsset>,
    surface: Surface,
    palette: Option<&'a [Mat4]>,
    cached: Option<Blas>,
    wind: Option<u32>,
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
        wind: &mut WindRequests,
    ) -> Vec<Draw<'a>> {
        self.poses.begin(input.frame_slot);
        let camera = (snapshot.camera.world_pos - input.scene_origin).as_vec3();
        let mut draws = Vec::new();
        for item in snapshot.scene.instances() {
            let model = item.model_at(input.scene_origin);
            let pivot = model.w_axis.truncate() - camera;
            let skin = item.skin();
            let character = skin.count > 0 && !item.geometry().wind;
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
                let palette = if character && mesh.has_skin_stream() {
                    let start = skin.offset as usize;
                    matrices.get(start..start + skin.count as usize)
                } else {
                    None
                };
                if palette.is_some() && mesh.indices.len() < 3 {
                    continue;
                }
                let wind_offset = if input.wind == crate::RayWind::Near
                    && let Some(range) = WindRange::for_item(item, pivot, matrices.len())
                    && range.full
                {
                    wind.observe(id, skin.offset, skin.offset, skin.count, range);
                    Some(skin.offset)
                } else {
                    None
                };
                let cached = palette.and_then(|p| self.poses.mark(id, !material.cutout, p));
                Some(MeshDraw {
                    mesh,
                    palette,
                    cached,
                    wind: wind_offset,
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
                distance_sq: pivot.length_squared(),
                mesh,
            });
        }
        draws.sort_unstable_by(|a, b| {
            b.character
                .cmp(&a.character)
                .then_with(|| a.distance_sq.total_cmp(&b.distance_sq))
        });
        draws
    }
}

impl RayScene {
    /// Standard KHR skins tall foliage once per (asset, palette) rather than
    /// once per instance. A cutout instance forces non-opaque intersection
    /// testing, so tinted and opaque uses can safely share a single BLAS.
    fn resolve_khr_wind(
        &mut self,
        d: &Arc<VulkanDevice>,
        assets: &AssetRegistry,
        matrices: &[Mat4],
        requests: WindRequests,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<WindMap> {
        let selected = requests.select(
            &mut self.selected_wind,
            (MAX_WIND_POSES, MAX_DEFORMED_VERTS),
            |id, full| {
                if !full {
                    return None;
                }
                let mesh = assets.get(AssetHandle::<MeshAsset>::new(id))?;
                if !mesh.has_skin_stream() || mesh.indices.len() < 3 {
                    return None;
                }
                let cost = mesh.positions.len().max(mesh.indices.len() / 3);
                Some((mesh, cost))
            },
        );
        let mut poses = WindMap::with_capacity(selected.len());
        let mut misses = Vec::new();
        for pose in selected {
            let start = pose.offset as usize;
            let Some(palette) = matrices.get(start..start + pose.count as usize) else {
                continue;
            };
            self.wind_stats[0] += 1;
            self.wind_stats[1] += (pose.asset.indices.len() / 3) as u32;
            if let Some(blas) = self.khr_pool.poses.mark(pose.id, true, palette) {
                poses.insert((pose.id, pose.offset), blas);
            } else {
                misses.push((pose, palette));
            }
        }
        // Mark both character and wind hits before reusing completed slots.
        self.khr_pool.poses.recycle();
        for (pose, palette) in misses {
            let blas =
                self.khr_pool
                    .poses
                    .resolve(d, pose.id, &pose.asset, true, palette, builds)?;
            poses.insert((pose.id, pose.offset), blas);
        }
        Ok(poses)
    }

    pub(super) fn emit_khr_instances(
        &mut self,
        d: &Arc<VulkanDevice>,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: &mut RayInput<'_>,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<KhrWind> {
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
        let mut requests = WindRequests::default();
        let blocks = &snapshot.scene.static_frame;
        let base = self.persistent.collect_static_wind(
            blocks,
            blocks
                .valid_wind(uploaded)
                .filter(|_| input.wind == crate::RayWind::Near),
            snapshot.camera.world_pos,
            &mut requests,
            |_| {},
        );
        let draws = self.khr_pool.ordered_draws(
            snapshot,
            assets,
            input,
            &matrices[..uploaded],
            &mut requests,
        );
        let poses = self.resolve_khr_wind(d, assets, &matrices[..uploaded], requests, builds)?;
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
            let wind = mesh.wind.and_then(|off| poses.get(&(id, off))).copied();
            let blas = if let Some(blas) = wind {
                self.wind_stats[2] += 1;
                blas
            } else if let Some(blas) = mesh.cached {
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
        Ok(KhrWind { base, poses })
    }
}
