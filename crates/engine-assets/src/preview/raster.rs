//! Pure-CPU studio PBR triangle clipper and software rasterizer for 3D asset previews.

use super::canvas::{CameraMatrices, Framebuffer};
use super::shading::{
    LightRig, aces_tonemap, eval_uv_checker, light_rig, linear_to_bgra, sample_albedo, shade_pbr,
};
use super::{AssetPreviewMode, PreviewLightPreset};
use crate::{AssetRegistry, MaterialAsset, MaterialFlags, ShadingModel, TextureAsset};
use glam::{Vec2, Vec3, Vec4};
use std::sync::Arc;

pub(super) struct PreviewMesh<'a> {
    pub(super) positions: &'a [[f32; 3]],
    pub(super) normals: &'a [[f32; 3]],
    pub(super) uvs: &'a [[f32; 2]],
    pub(super) indices: &'a [u32],
}

pub(super) struct PreviewStyle<'a> {
    pub(super) material: &'a MaterialAsset,
    pub(super) textures: &'a MaterialTextures,
    pub(super) mode: AssetPreviewMode,
    pub(super) light: PreviewLightPreset,
}

pub(super) struct MaterialTextures {
    pub(super) albedo: Option<Arc<TextureAsset>>,
    pub(super) normal: Option<Arc<TextureAsset>>,
    pub(super) orm: Option<Arc<TextureAsset>>,
}

impl MaterialTextures {
    pub(super) fn resolve(registry: &AssetRegistry, mat: &MaterialAsset) -> Self {
        Self {
            albedo: mat.albedo_tex.and_then(|h| registry.get(h)),
            normal: mat.normal_tex.and_then(|h| registry.get(h)),
            orm: mat.orm_tex.and_then(|h| registry.get(h)),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ClipVert {
    clip: Vec4,
    pos: Vec3,
    normal: Vec3,
    uv: Vec2,
}

impl ClipVert {
    #[inline]
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            clip: self.clip.lerp(other.clip, t),
            pos: self.pos.lerp(other.pos, t),
            normal: self.normal.lerp(other.normal, t),
            uv: self.uv.lerp(other.uv, t),
        }
    }
}

/// Sutherland-Hodgman homogeneous near-plane clip (`clip.w >= eps` and `clip.z >= 0`),
/// emitting 0, 1, or 2 triangles so close zooms never drop whole triangles abruptly.
fn clip_triangle_near(v: [ClipVert; 3], out: &mut [[ClipVert; 3]; 2]) -> usize {
    const NEAR_EPS: f32 = 1e-4;
    let d = [
        v[0].clip.z.min(v[0].clip.w - NEAR_EPS),
        v[1].clip.z.min(v[1].clip.w - NEAR_EPS),
        v[2].clip.z.min(v[2].clip.w - NEAR_EPS),
    ];
    if d[0] >= 0.0 && d[1] >= 0.0 && d[2] >= 0.0 {
        out[0] = v;
        return 1;
    }
    if d[0] < 0.0 && d[1] < 0.0 && d[2] < 0.0 {
        return 0;
    }
    let mut poly = [v[0]; 4];
    let mut count = 0usize;
    for i in 0..3 {
        let j = (i + 1) % 3;
        let (a, b) = (v[i], v[j]);
        let (da, db) = (d[i], d[j]);
        let a_in = da >= 0.0;
        let b_in = db >= 0.0;
        if a_in {
            poly[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let t = (da / (da - db)).clamp(0.0, 1.0);
            poly[count] = a.lerp(b, t);
            count += 1;
        }
    }
    if count < 3 {
        return 0;
    }
    out[0] = [poly[0], poly[1], poly[2]];
    if count == 4 {
        out[1] = [poly[0], poly[2], poly[3]];
        2
    } else {
        1
    }
}

struct RasterContext<'a> {
    material: &'a MaterialAsset,
    textures: &'a MaterialTextures,
    mode: AssetPreviewMode,
    rig: LightRig,
    double_sided: bool,
    needs_normal: bool,
    needs_albedo: bool,
}

struct TriAttrs<'a> {
    sub: &'a [ClipVert; 3],
    tangent: Vec3,
    wire_edge_scale: Vec3,
    backfacing: bool,
}

struct FragmentSample {
    uv: Vec2,
    base_col: Vec3,
    screen_w: Vec3,
    persp_b: Vec3,
}

fn shade_fragment(
    ctx: &RasterContext<'_>,
    cam_eye: Vec3,
    tri: &TriAttrs<'_>,
    frag: FragmentSample,
) -> [u8; 4] {
    let [v0, v1, v2] = tri.sub;
    let b = frag.persp_b;
    let mut color = match ctx.mode {
        AssetPreviewMode::Albedo => frag.base_col,
        AssetPreviewMode::UvChecker => eval_uv_checker(frag.uv),
        AssetPreviewMode::Normals | AssetPreviewMode::Shaded | AssetPreviewMode::Wireframe => {
            let mut n = (v0.normal * b.x + v1.normal * b.y + v2.normal * b.z).normalize_or(Vec3::Y);
            if tri.backfacing {
                n = -n;
            }
            if let Some(ntex) = &ctx.textures.normal {
                let ns = ntex.sample_bilinear(frag.uv, ntex.srgb);
                let tn = Vec3::new(
                    ns.x * 2.0 - 1.0,
                    ns.y * 2.0 - 1.0,
                    (ns.z * 2.0 - 1.0).max(0.05),
                )
                .normalize_or(Vec3::Z);
                let t = (tri.tangent - n * tri.tangent.dot(n)).normalize_or(Vec3::X);
                let bitan = n.cross(t).normalize_or(Vec3::Z);
                n = (t * tn.x + bitan * tn.y + n * tn.z).normalize_or(n);
            }
            if ctx.mode == AssetPreviewMode::Normals {
                n * 0.5 + Vec3::splat(0.5)
            } else {
                let world_p = v0.pos * b.x + v1.pos * b.y + v2.pos * b.z;
                let view_dir = (cam_eye - world_p).normalize_or(Vec3::Z);
                shade_pbr(
                    ctx.material,
                    ctx.textures,
                    frag.uv,
                    frag.base_col,
                    n,
                    view_dir,
                    &ctx.rig,
                )
            }
        }
    };

    if ctx.mode == AssetPreviewMode::Wireframe {
        let d_edge = (frag.screen_w.x * tri.wire_edge_scale.x)
            .min(frag.screen_w.y * tri.wire_edge_scale.y)
            .min(frag.screen_w.z * tri.wire_edge_scale.z);
        let wire = (1.0 - (d_edge / 1.15).clamp(0.0, 1.0)).powi(2);
        color = color.lerp(Vec3::new(0.45, 0.85, 1.0), wire * 0.78);
    }

    let out = if matches!(
        ctx.mode,
        AssetPreviewMode::Shaded | AssetPreviewMode::Wireframe
    ) {
        aces_tonemap(color)
    } else {
        color.clamp(Vec3::ZERO, Vec3::ONE)
    };
    linear_to_bgra(out)
}

fn rasterize_triangle(
    fb: &mut Framebuffer,
    cam: &CameraMatrices,
    sub: &[ClipVert; 3],
    ctx: &RasterContext<'_>,
) {
    let (c0, c1, c2) = (sub[0].clip, sub[1].clip, sub[2].clip);
    if c0.w <= 1e-4 || c1.w <= 1e-4 || c2.w <= 1e-4 {
        return;
    }
    let w = fb.width as f32;
    let h = fb.height as f32;
    let wi = fb.width as i32;
    let hi = fb.height as i32;
    let (iw0, iw1, iw2) = (1.0 / c0.w, 1.0 / c1.w, 1.0 / c2.w);
    let ndc0 = c0.truncate() * iw0;
    let ndc1 = c1.truncate() * iw1;
    let ndc2 = c2.truncate() * iw2;

    let s0 = Vec2::new((ndc0.x * 0.5 + 0.5) * w, (0.5 - ndc0.y * 0.5) * h);
    let s1 = Vec2::new((ndc1.x * 0.5 + 0.5) * w, (0.5 - ndc1.y * 0.5) * h);
    let s2 = Vec2::new((ndc2.x * 0.5 + 0.5) * w, (0.5 - ndc2.y * 0.5) * h);

    let area = edge_fn(s0, s1, s2);
    if area.abs() < 1e-4 {
        return;
    }
    let backfacing = area < 0.0;
    if backfacing && !ctx.double_sided {
        return;
    }
    let inv_area = 1.0 / area;

    let min_x = s0.x.min(s1.x).min(s2.x).floor().max(0.0) as i32;
    let max_x = s0.x.max(s1.x).max(s2.x).ceil().min((wi - 1) as f32) as i32;
    let min_y = s0.y.min(s1.y).min(s2.y).floor().max(0.0) as i32;
    let max_y = s0.y.max(s1.y).max(s2.y).ceil().min((hi - 1) as f32) as i32;
    if min_x > max_x || min_y > max_y {
        return;
    }

    let (uv0, uv1, uv2) = (sub[0].uv, sub[1].uv, sub[2].uv);
    let tangent = if ctx.needs_normal && ctx.textures.normal.is_some() {
        compute_tangent(
            sub[1].pos - sub[0].pos,
            sub[2].pos - sub[0].pos,
            uv1 - uv0,
            uv2 - uv0,
        )
    } else {
        Vec3::X
    };
    let wire_edge_scale = if ctx.mode == AssetPreviewMode::Wireframe {
        let e0 = (s2 - s1).length().max(1.0);
        let e1 = (s0 - s2).length().max(1.0);
        let e2 = (s1 - s0).length().max(1.0);
        Vec3::new(area.abs() / e0, area.abs() / e1, area.abs() / e2)
    } else {
        Vec3::ZERO
    };
    let tri = TriAttrs {
        sub,
        tangent,
        wire_edge_scale,
        backfacing,
    };

    for py in min_y..=max_y {
        let fy = py as f32 + 0.5;
        let row = (py as usize) * (fb.width as usize);
        for px in min_x..=max_x {
            let p = Vec2::new(px as f32 + 0.5, fy);
            let w0 = edge_fn(s1, s2, p) * inv_area;
            let w1 = edge_fn(s2, s0, p) * inv_area;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let z = ndc0.z * w0 + ndc1.z * w1 + ndc2.z * w2;
            if !(0.0..=1.0).contains(&z) {
                continue;
            }
            let idx = row + px as usize;
            if z >= fb.depth[idx] {
                continue;
            }

            let inv_w = w0 * iw0 + w1 * iw1 + w2 * iw2;
            let b0 = (w0 * iw0) / inv_w;
            let b1 = (w1 * iw1) / inv_w;
            let b2 = 1.0 - b0 - b1;
            let uv = uv0 * b0 + uv1 * b1 + uv2 * b2;

            let base_col = if ctx.needs_albedo {
                let (col, alpha) = sample_albedo(ctx.material, ctx.textures, uv);
                if ctx.material.alpha_cutoff > 0.0 && alpha < ctx.material.alpha_cutoff {
                    continue;
                }
                col
            } else {
                Vec3::ZERO
            };
            fb.depth[idx] = z;

            let px_out = shade_fragment(
                ctx,
                cam.eye,
                &tri,
                FragmentSample {
                    uv,
                    base_col,
                    screen_w: Vec3::new(w0, w1, w2),
                    persp_b: Vec3::new(b0, b1, b2),
                },
            );
            fb.bgra[idx * 4..idx * 4 + 4].copy_from_slice(&px_out);
        }
    }
}

pub(super) fn rasterize_mesh(
    fb: &mut Framebuffer,
    cam: &CameraMatrices,
    mesh: PreviewMesh<'_>,
    style: PreviewStyle<'_>,
) {
    let ctx = RasterContext {
        material: style.material,
        textures: style.textures,
        mode: style.mode,
        rig: light_rig(style.light),
        double_sided: style.material.flags.contains(MaterialFlags::DOUBLE_SIDED)
            || style.material.shading == ShadingModel::FOLIAGE,
        needs_normal: !matches!(
            style.mode,
            AssetPreviewMode::Albedo | AssetPreviewMode::UvChecker
        ),
        needs_albedo: style.mode != AssetPreviewMode::UvChecker
            || style.material.alpha_cutoff > 0.0,
    };

    let vcount = mesh.positions.len();
    let mut clips = Vec::with_capacity(vcount);
    for &p in mesh.positions {
        clips.push(cam.view_proj * Vec4::new(p[0], p[1], p[2], 1.0));
    }

    let mut clipped = [[ClipVert::default(); 3]; 2];

    for &tri in mesh.indices.as_chunks::<3>().0 {
        let [i0, i1, i2] = tri.map(|i| i as usize);
        if i0 >= vcount || i1 >= vcount || i2 >= vcount {
            continue;
        }
        let vertex = |i: usize| ClipVert {
            clip: clips[i],
            pos: Vec3::from_array(mesh.positions[i]),
            normal: Vec3::from_array(mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0])),
            uv: Vec2::from_array(mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0])),
        };
        let clipped_count = clip_triangle_near([vertex(i0), vertex(i1), vertex(i2)], &mut clipped);
        for sub in &clipped[..clipped_count] {
            rasterize_triangle(fb, cam, sub, &ctx);
        }
    }
}

fn compute_tangent(e1: Vec3, e2: Vec3, duv1: Vec2, duv2: Vec2) -> Vec3 {
    let det = duv1.x * duv2.y - duv2.x * duv1.y;
    if det.abs() < 1e-6 {
        return Vec3::X;
    }
    ((e1 * duv2.y - e2 * duv1.y) / det).normalize_or(Vec3::X)
}

#[inline]
fn edge_fn(a: Vec2, b: Vec2, p: Vec2) -> f32 {
    (p.x - a.x) * (b.y - a.y) - (p.y - a.y) * (b.x - a.x)
}
