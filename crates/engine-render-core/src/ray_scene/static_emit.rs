//! Fast affine static-row transform & direct-mapped L1 caches shared by `RayScene` and `PersistentRayPool`.

use super::RayMaterial;
use super::surfaces::Blas;
use engine_assets::MaterialKey;
use engine_core::AssetId;
use std::collections::HashMap;

/// Fast row-major 3×4 affine transform + 3×3 determinant check directly from `StaticRow::model`,
/// avoiding per-instance `Mat4` construction, 4×4 determinant, and transpose round-trips.
#[inline]
pub(super) fn static_row_transform(m: [[f32; 4]; 3], delta: glam::Vec3) -> Option<[f32; 12]> {
    let [r0, r1, r2] = m;
    let out = [
        r0[0],
        r0[1],
        r0[2],
        r0[3] + delta.x,
        r1[0],
        r1[1],
        r1[2],
        r1[3] + delta.y,
        r2[0],
        r2[1],
        r2[2],
        r2[3] + delta.z,
    ];
    if !out.iter().all(|v| v.is_finite()) {
        return None;
    }
    let det = r0[0] * (r1[1] * r2[2] - r1[2] * r2[1]) - r0[1] * (r1[0] * r2[2] - r1[2] * r2[0])
        + r0[2] * (r1[0] * r2[1] - r1[1] * r2[0]);
    (det.abs() >= 1e-12).then_some(out)
}

/// Per-frame direct-mapped L1 caches eliminating ~30k SipHash lookups/frame across
/// HLOD tree-ordered and `FastGeoStaticCluster` static pages.
#[derive(Default)]
pub(super) struct StaticEmitCache {
    blas_l1: Vec<(u64, AssetId, Option<Blas>)>,
    mat_l1: Vec<(u64, AssetId, RayMaterial)>,
}

impl StaticEmitCache {
    #[inline]
    pub(super) fn ensure_sized(&mut self) {
        if self.blas_l1.len() != 4096 {
            self.blas_l1.resize(4096, (0, AssetId::INVALID, None));
        }
        if self.mat_l1.len() != 1024 {
            self.mat_l1
                .resize(1024, (0, AssetId::INVALID, RayMaterial::default()));
        }
    }

    #[inline]
    pub(super) fn lookup_blas(
        &mut self,
        epoch: u64,
        id: AssetId,
        bottom: &HashMap<AssetId, Blas>,
    ) -> Option<Blas> {
        let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize & 4095;
        let entry = self.blas_l1[idx];
        if entry.0 == epoch && entry.1 == id {
            return entry.2;
        }
        let resolved = bottom.get(&id).copied();
        self.blas_l1[idx] = (epoch, id, resolved);
        resolved
    }

    #[inline]
    pub(super) fn lookup_material(
        &mut self,
        epoch: u64,
        id: AssetId,
        materials: &dyn Fn(MaterialKey) -> RayMaterial,
    ) -> RayMaterial {
        let idx = (id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize & 1023;
        let entry = self.mat_l1[idx];
        if entry.0 == epoch && entry.1 == id {
            return entry.2;
        }
        let resolved = materials(MaterialKey::new(id));
        self.mat_l1[idx] = (epoch, id, resolved);
        resolved
    }
}
