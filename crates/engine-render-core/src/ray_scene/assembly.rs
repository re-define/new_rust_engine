//! Shared `NaniteAssemblyAsset` part expansion and per-frame lookup cache used by both
//! MegaGeometry (`mega_frame/collect.rs`) and standard KHR (`khr_blas/draws.rs`) ray-scene paths.

use super::is_valid_affine;
use crate::{RenderItem, snapshot::pack_unorm8x4};
use engine_assets::{AssetRegistry, NaniteAssemblyAsset};
use engine_core::{AssetHandle, AssetId};
use glam::{DVec3, Mat4};
use std::sync::Arc;

#[inline]
pub(super) fn previous_model(item: RenderItem<'_>, origin: DVec3, model: Mat4) -> Mat4 {
    if item.motion_valid() {
        item.previous_model_at(origin)
    } else {
        model
    }
}

#[inline]
pub(super) fn previous_skin_offset(item: RenderItem<'_>, uploaded: usize) -> u32 {
    let skin = item.skin();
    if item.motion_valid() && skin.previous.saturating_add(skin.count) as usize <= uploaded {
        skin.previous
    } else {
        skin.offset
    }
}

pub(super) struct AssemblyExpandCtx<'a> {
    pub assets: &'a AssetRegistry,
    pub origin: DVec3,
    pub matrices: &'a [Mat4],
    pub uploaded: usize,
}

pub(super) struct ResolvedAssemblyPart {
    pub mesh_id: AssetId,
    pub material_id: AssetId,
    pub model: Mat4,
    pub previous: Mat4,
    pub tint: u32,
    pub casts: bool,
    pub is_dynamic: bool,
}

/// Bounded per-frame cache avoiding repeated `AssetRegistry` lookups and `Arc` refcount bumps
/// when many instances reference the same `NaniteAssemblyAsset`.
pub(super) struct AssemblyCache {
    entries: Vec<(AssetId, Option<Arc<NaniteAssemblyAsset>>)>,
    overflow: Option<Arc<NaniteAssemblyAsset>>,
}

impl AssemblyCache {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            overflow: None,
        }
    }

    fn resolve(&mut self, assets: &AssetRegistry, asm_id: AssetId) -> Option<&NaniteAssemblyAsset> {
        if let Some(pos) = self.entries.iter().position(|(cid, _)| *cid == asm_id) {
            return self.entries[pos].1.as_deref();
        }
        let fetched = assets.get(AssetHandle::<NaniteAssemblyAsset>::new(asm_id));
        if self.entries.len() < 64 {
            self.entries.push((asm_id, fetched));
            return self.entries.last().unwrap().1.as_deref();
        }
        self.overflow = fetched;
        self.overflow.as_deref()
    }

    pub(super) fn try_for_each_part<E>(
        &mut self,
        ctx: &AssemblyExpandCtx<'_>,
        item: RenderItem<'_>,
        model: Mat4,
        mut on_part: impl FnMut(ResolvedAssemblyPart) -> Result<(), E>,
    ) -> Result<(), E> {
        let Some(assembly) = self.resolve(ctx.assets, item.geometry().assembly) else {
            return Ok(());
        };
        let skin = item.skin();
        let has_skin = skin.count > 0;
        let is_dynamic = item.dynamic() || has_skin;
        let prev_m = if is_dynamic {
            previous_model(item, ctx.origin, model)
        } else {
            model
        };
        let model_ok = !has_skin && is_valid_affine(model);
        let tint = item.surface().tint;
        let casts = item.geometry().cast_shadow;
        let prev_b = if has_skin {
            previous_skin_offset(item, ctx.uploaded)
        } else {
            0
        };
        for p in &assembly.placements {
            let Some(part) = assembly.parts.get(p.part_index as usize) else {
                continue;
            };
            let mesh_id = part.mesh.id;
            if !mesh_id.is_valid() {
                continue;
            }
            let (part_model, part_prev) = if !has_skin && p.local_transform == Mat4::IDENTITY {
                if !model_ok {
                    continue;
                }
                (model, prev_m)
            } else {
                let bone = |base: u32| {
                    if p.bone_index >= skin.count {
                        return Mat4::IDENTITY;
                    }
                    ctx.matrices
                        .get(base.saturating_add(p.bone_index) as usize)
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                };
                let m = model * bone(skin.offset) * p.local_transform;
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
            on_part(ResolvedAssemblyPart {
                mesh_id,
                material_id: part.material.id,
                model: part_model,
                previous: part_prev,
                tint: pack_unorm8x4(std::array::from_fn(|i| tint[i] * p.tint[i])),
                casts,
                is_dynamic,
            })?;
        }
        Ok(())
    }

    pub(super) fn for_each_part(
        &mut self,
        ctx: &AssemblyExpandCtx<'_>,
        item: RenderItem<'_>,
        model: Mat4,
        mut on_part: impl FnMut(ResolvedAssemblyPart),
    ) {
        let Ok(()) = self.try_for_each_part::<std::convert::Infallible>(ctx, item, model, |part| {
            on_part(part);
            Ok(())
        });
    }
}
