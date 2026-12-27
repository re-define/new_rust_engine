//! Joint filtering of unresolved opaque trim and an emissive backing.
//! Project both layers into the same depth buffer. Counting triangles or
//! summing their unfolded areas would count the back of a closed shell twice.
use crate::{MaterialAsset, MaterialFlags, MeshAsset, MeshFlags, ShadingModel, appearance::Sample};
use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

#[derive(Clone, Copy, Debug)]
pub struct CoverageProxy {
    /// Distance between details in local mesh units.
    pub pitch: f32,
    pub radiance: [f32; 3],
    /// Backing fraction on the shell of a 3×3×3 cube, X fastest.
    /// Element 13 is the unused center.
    pub open: [f32; 27],
    pub color: [f32; 3],
    pub roughness: f32,
    pub metal: f32,
}

/// Rasterize an orthographic projection at integer sample centers. The
/// caller chooses how to resolve overlaps and what attributes to interpolate.
pub(crate) fn raster<const N: usize>(
    [a, b, c]: [Vec3; 3],
    mut visit: impl FnMut(usize, usize, Vec3),
) {
    let ab = (b - a).truncate();
    let ac = (c - a).truncate();
    let area = ab.perp_dot(ac);
    if area.abs() < 1e-8 {
        return;
    }
    let lo = a.min(b).min(c).truncate().ceil().max(Vec2::ZERO).as_ivec2();
    let hi = a
        .max(b)
        .max(c)
        .truncate()
        .floor()
        .min(Vec2::splat((N - 1) as f32))
        .as_ivec2();
    for y in lo.y..=hi.y {
        for x in lo.x..=hi.x {
            let offset = Vec2::new(x as f32, y as f32) - a.truncate();
            let u = offset.perp_dot(ac) / area;
            let v = ab.perp_dot(offset) / area;
            if u >= 0. && v >= 0. && u + v <= 1. {
                visit(x as usize, y as usize, Vec3::new(1. - u - v, u, v));
            }
        }
    }
}

const N: usize = 192;
fn project(mesh: &MeshAsset, center: Vec3, direction: Vec3, scale: f32, depths: &mut [f32]) {
    let u = direction.any_orthonormal_vector();
    let v = direction.cross(u);
    let points: Vec<_> = mesh
        .positions
        .iter()
        .map(|p| {
            let d = Vec3::from(*p) - center;
            (Vec2::new(u.dot(d), v.dot(d)) * scale + Vec2::splat((N - 1) as f32 * 0.5))
                .extend(direction.dot(d))
        })
        .collect();
    depths.fill(f32::NEG_INFINITY);
    for tri in mesh.indices.chunks_exact(3) {
        let p = [tri[0], tri[1], tri[2]].map(|i| points[i as usize]);
        let z = Vec3::from(p.map(|p| p.z));
        raster::<N>(p, |x, y, w| {
            let d = &mut depths[x + y * N];
            *d = d.max(w.dot(z));
        });
    }
}

fn visible_fractions(detail: &MeshAsset, backing: &MeshAsset) -> Result<[f32; 27]> {
    let (lo, hi) = detail.positions.iter().chain(&backing.positions).fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(lo, hi), &p| (lo.min(p.into()), hi.max(p.into())),
    );
    let center = (lo + hi) * 0.5;
    let span = lo.distance(hi);
    ensure!(span.is_finite() && span > 0., "empty coverage bounds");
    let scale = (N - 1) as f32 / span;
    let mut fractions = [0.; 27];
    let mut a = vec![0.; N * N];
    let mut b = vec![0.; N * N];
    let mut overlaps = 0;
    // The shell shares corners and edges across faces. Oblique views see
    // gaps that a single axial projection may miss.
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                if [x, y, z] == [0; 3] {
                    continue;
                }
                let dir = Vec3::new(x as f32, y as f32, z as f32).normalize();
                project(detail, center, dir, scale, &mut a);
                project(backing, center, dir, scale, &mut b);
                let mut open = 0;
                let mut area = 0;
                for (&front, &back) in a.iter().zip(&b) {
                    open += u32::from(back > front);
                    area += u32::from(back.is_finite() || front.is_finite());
                    overlaps += u32::from(back.is_finite() && front.is_finite());
                }
                let index = (13 + x + 3 * y + 9 * z) as usize;
                fractions[index] = open as f32 / area.max(1) as f32;
            }
        }
    }
    ensure!(overlaps > 0, "coverage layers never overlap");
    Ok(fractions)
}

/// The layers must share an object frame and move as a single rigid object.
/// Return independent material variants so unrelated uses stay unfiltered.
pub fn bake_coverage_pair(
    detail: &MeshAsset,
    backing: &MeshAsset,
    pitch: f32,
) -> Result<[MaterialAsset; 2]> {
    ensure!(pitch.is_finite() && pitch > 0., "invalid detail pitch");
    for mesh in [detail, backing] {
        ensure!(
            mesh.joints.is_empty()
                && !mesh.flags.contains(MeshFlags::ALLOW_VOXEL_FALLBACK)
                && !mesh.indices.is_empty()
                && mesh.indices.len().is_multiple_of(3)
                && mesh
                    .indices
                    .iter()
                    .all(|&i| (i as usize) < mesh.positions.len())
                && mesh.positions.iter().flatten().all(|p| p.is_finite()),
            "expected rigid triangles"
        );
        let m = &mesh
            .bake_surface
            .as_ref()
            .context("missing authored surface")?
            .material;
        ensure!(
            m.alpha_cutoff <= 0.
                && m.layers == Default::default()
                && m.program.is_none()
                && m.flags.0 & !(MaterialFlags::DOUBLE_SIDED.0 | MaterialFlags::TOP_COAT.0) == 0,
            "unsupported coverage material {}",
            m.name
        );
    }
    let surface = detail.bake_surface.as_ref().unwrap();
    let front = &surface.material;
    let back = &backing.bake_surface.as_ref().unwrap().material;
    ensure!(
        front.shading == ShadingModel::PBR
            && front.emissive == [0.; 3]
            && back.shading == ShadingModel::EMITTER
            && back.albedo_tex.is_none(),
        "expected PBR detail over a constant emitter"
    );
    let mut mean = Sample::default();
    let mut area = 0.;
    for tri in detail.indices.chunks_exact(3) {
        let ids = [tri[0], tri[1], tri[2]].map(|i| i as usize);
        let [a, b, c] = ids.map(|i| Vec3::from(detail.positions[i]));
        let w = (b - a).cross(c - a).length();
        let uv = ids
            .map(|i| Vec2::from(detail.uvs.get(i).copied().unwrap_or_default()))
            .into_iter()
            .sum::<Vec2>()
            / 3.;
        mean.add(surface.sample(uv), w);
        area += w;
    }
    ensure!(area.is_finite() && area > 0., "degenerate coverage detail");
    let mean = mean.scaled(1. / area);
    let filter = CoverageProxy {
        pitch,
        open: visible_fractions(detail, backing)?,
        radiance: std::array::from_fn(|i| back.emissive[i].max(back.base_color[i])),
        color: mean.color.to_array(),
        roughness: (mean.rough2 + mean.slope).min(1.).sqrt(),
        metal: mean.metal,
    };
    Ok([front, back].map(|m| MaterialAsset {
        coverage: Some(Box::new(filter)),
        ..m.clone()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetRegistry, primitives::unit_cube};

    fn patch(x: f32, z: f32, emissive: bool) -> MeshAsset {
        let mut m = unit_cube();
        m.positions = vec![[-x, -1., z], [x, -1., z], [x, 1., z], [-x, 1., z]];
        m.indices = vec![0, 1, 2, 2, 3, 0];
        m.flags = MeshFlags::NONE;
        let mut mat = MaterialAsset::default();
        if emissive {
            mat.shading = ShadingModel::EMITTER;
            mat.emissive = [8., 2., 1.];
        }
        m.bind_bake_surface(&mat, &AssetRegistry::new());
        m
    }

    #[test]
    fn joint_depth_sees_half_the_emitter_and_preserves_the_reverse_side() {
        let mut detail = patch(0.5, 0.001, false);
        // Overlap within one mesh must not add a second layer of occlusion.
        detail.indices.extend_from_within(..);
        let backing = patch(1., 0., true);
        let [a, b] = bake_coverage_pair(&detail, &backing, 0.1).unwrap();
        let filter = a.coverage.unwrap();
        assert!((filter.open[22] - 0.5).abs() < 0.015, "{filter:?}");
        assert!(filter.open[4] > 0.99);
        assert_eq!(filter.open, b.coverage.unwrap().open);
        assert_eq!(filter.radiance, [8., 2., 1.]);
        assert!(detail.bake_surface.unwrap().material.coverage.is_none());
    }

    #[test]
    fn independent_or_nonconstant_layers_need_the_live_surface() {
        let detail = patch(0.5, 0.001, false);
        let mut backing = patch(1., 0., true);
        for pitch in [0., -1., f32::NAN] {
            assert!(bake_coverage_pair(&detail, &backing, pitch).is_err());
        }
        backing.flags |= MeshFlags::ALLOW_VOXEL_FALLBACK;
        assert!(bake_coverage_pair(&detail, &backing, 0.1).is_err());
        backing.flags = MeshFlags::NONE;
        std::sync::Arc::make_mut(backing.bake_surface.as_mut().unwrap())
            .material
            .layers
            .anisotropy = 0.3;
        assert!(bake_coverage_pair(&detail, &backing, 0.1).is_err());
    }
}
