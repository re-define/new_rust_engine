//! Pure-CPU studio PBR rasterizer for sub-window 3D/2D asset previews (BGRA8 output).

use crate::{
    AssetRegistry, MaterialAsset, MaterialFlags, ShadingModel, TextureAsset,
};
use glam::{Mat4, Vec2, Vec3, Vec4};
use std::sync::Arc;

use super::{AssetPreviewMode, PreviewCamera, PreviewLightPreset};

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

pub(super) struct Framebuffer {
    pub(super) width: u32,
    pub(super) height: u32,
    /// BGRA8 premultiplied/opaque pixels matching `gpui::RenderImage`.
    pub(super) bgra: Vec<u8>,
    pub(super) depth: Vec<f32>,
}

impl Framebuffer {
    pub(super) fn new(width: u32, height: u32, light: PreviewLightPreset) -> Self {
        let w = width.clamp(64, 1024);
        let h = height.clamp(64, 1024);
        let count = (w as usize) * (h as usize);
        let mut bgra = vec![0u8; count * 4];
        let (top, bot) = match light {
            PreviewLightPreset::Studio => (Vec3::new(0.11, 0.14, 0.19), Vec3::new(0.05, 0.06, 0.09)),
            PreviewLightPreset::Outdoor => (Vec3::new(0.24, 0.36, 0.54), Vec3::new(0.12, 0.14, 0.17)),
            PreviewLightPreset::WarmKey => (Vec3::new(0.16, 0.13, 0.12), Vec3::new(0.06, 0.05, 0.06)),
            PreviewLightPreset::Rim => (Vec3::new(0.05, 0.07, 0.11), Vec3::new(0.02, 0.03, 0.05)),
        };
        for y in 0..h {
            let t = y as f32 / (h.max(2) - 1) as f32;
            let c = top.lerp(bot, t);
            let px = linear_to_bgra(c);
            let row = (y as usize) * (w as usize) * 4;
            for x in 0..w as usize {
                bgra[row + x * 4..row + x * 4 + 4].copy_from_slice(&px);
            }
        }
        Self {
            width: w,
            height: h,
            bgra,
            depth: vec![f32::INFINITY; count],
        }
    }

    #[inline]
    pub(super) fn plot_blend(&mut self, x: i32, y: i32, z: f32, col: Vec3, alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        if z > self.depth[idx] {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let p = idx * 4;
        let dst = linear_from_bgra([
            self.bgra[p],
            self.bgra[p + 1],
            self.bgra[p + 2],
            self.bgra[p + 3],
        ]);
        let blended = dst.lerp(col, a);
        self.bgra[p..p + 4].copy_from_slice(&linear_to_bgra(blended));
        if a > 0.95 {
            self.depth[idx] = z;
        }
    }
}

pub(super) struct CameraMatrices {
    pub(super) eye: Vec3,
    pub(super) view_proj: Mat4,
}

pub(super) fn build_camera(
    center: Vec3,
    radius: f32,
    cam: PreviewCamera,
    aspect: f32,
) -> CameraMatrices {
    let r = radius.max(0.15);
    let dist = (r * 2.55 / cam.zoom.clamp(0.25, 8.0)).max(r * 0.35);
    let pitch = cam.pitch.clamp(-1.42, 1.42);
    let (sy, cy) = cam.yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let dir = Vec3::new(cp * sy, sp, cp * cy);
    let right = Vec3::Y.cross(dir).normalize_or(Vec3::X);
    let up = dir.cross(right).normalize_or(Vec3::Y);
    let target = center + (right * cam.pan[0] + up * cam.pan[1]) * r;
    let eye = target + dir * dist;
    let near = (dist - r * 3.5).max(r * 0.01).max(0.005);
    let far = (dist + r * 6.0).max(near + 10.0);
    let view = Mat4::look_at_rh(eye, target, Vec3::Y);
    let proj = Mat4::perspective_rh(42.0f32.to_radians(), aspect.max(0.25), near, far);
    CameraMatrices {
        eye,
        view_proj: proj * view,
    }
}

pub(super) fn draw_line_3d(
    fb: &mut Framebuffer,
    view_proj: Mat4,
    a: Vec3,
    b: Vec3,
    color: Vec3,
    alpha: f32,
) {
    let mut ca = view_proj * a.extend(1.0);
    let mut cb = view_proj * b.extend(1.0);
    // Clip segment against near plane (z >= 0 in RH perspective_rh [0..1] depth).
    let near_eps = 1e-4;
    if ca.w <= near_eps && cb.w <= near_eps {
        return;
    }
    if ca.w <= near_eps {
        let t = (near_eps - ca.w) / (cb.w - ca.w);
        ca = ca.lerp(cb, t);
    } else if cb.w <= near_eps {
        let t = (near_eps - cb.w) / (ca.w - cb.w);
        cb = cb.lerp(ca, t);
    }
    let pa = ca.truncate() / ca.w;
    let pb = cb.truncate() / cb.w;
    let w = fb.width as f32;
    let h = fb.height as f32;
    let sx0 = (pa.x * 0.5 + 0.5) * w;
    let sy0 = (0.5 - pa.y * 0.5) * h;
    let sx1 = (pb.x * 0.5 + 0.5) * w;
    let sy1 = (0.5 - pb.y * 0.5) * h;
    let dx = sx1 - sx0;
    let dy = sy1 - sy0;
    let steps = dx.abs().max(dy.abs()).ceil().min(2048.0) as i32;
    if steps <= 0 {
        fb.plot_blend(sx0.round() as i32, sy0.round() as i32, pa.z, color, alpha);
        return;
    }
    let inv = 1.0 / steps as f32;
    for i in 0..=steps {
        let t = i as f32 * inv;
        let x = (sx0 + dx * t).round() as i32;
        let y = (sy0 + dy * t).round() as i32;
        let z = pa.z + (pb.z - pa.z) * t;
        if (0.0..=1.0).contains(&z) {
            fb.plot_blend(x, y, z, color, alpha);
        }
    }
}

pub(super) fn draw_studio_grid(
    fb: &mut Framebuffer,
    view_proj: Mat4,
    center: Vec3,
    min_y: f32,
    radius: f32,
) {
    let half = (radius * 1.8).max(0.5);
    let n = 6i32;
    let step = half / n as f32;
    let y = min_y - radius * 0.01;
    let grid_col = Vec3::new(0.16, 0.21, 0.28);
    let major_col = Vec3::new(0.24, 0.31, 0.40);
    for i in -n..=n {
        let offset = i as f32 * step;
        let col = if i == 0 { major_col } else { grid_col };
        let alpha = if i == 0 { 0.55 } else { 0.30 };
        draw_line_3d(
            fb,
            view_proj,
            Vec3::new(center.x - half, y, center.z + offset),
            Vec3::new(center.x + half, y, center.z + offset),
            col,
            alpha,
        );
        draw_line_3d(
            fb,
            view_proj,
            Vec3::new(center.x + offset, y, center.z - half),
            Vec3::new(center.x + offset, y, center.z + half),
            col,
            alpha,
        );
    }
    // Short RGB orientation axes at the grid center.
    let axis_len = half * 0.35;
    let origin = Vec3::new(center.x, y + 1e-4, center.z);
    draw_line_3d(fb, view_proj, origin, origin + Vec3::X * axis_len, Vec3::new(0.85, 0.22, 0.22), 0.85);
    draw_line_3d(fb, view_proj, origin, origin + Vec3::Y * axis_len, Vec3::new(0.22, 0.82, 0.30), 0.85);
    draw_line_3d(fb, view_proj, origin, origin + Vec3::Z * axis_len, Vec3::new(0.25, 0.50, 0.92), 0.85);
}

struct LightRig {
    key_dir: Vec3,
    key_col: Vec3,
    fill_dir: Vec3,
    fill_col: Vec3,
    rim_dir: Vec3,
    rim_col: Vec3,
    sky_top: Vec3,
    sky_bot: Vec3,
}

fn light_rig(preset: PreviewLightPreset) -> LightRig {
    match preset {
        PreviewLightPreset::Studio => LightRig {
            key_dir: Vec3::new(0.55, 0.72, 0.42).normalize(),
            key_col: Vec3::new(2.6, 2.48, 2.32),
            fill_dir: Vec3::new(-0.72, 0.35, 0.58).normalize(),
            fill_col: Vec3::new(0.70, 0.88, 1.18),
            rim_dir: Vec3::new(-0.35, 0.52, -0.78).normalize(),
            rim_col: Vec3::new(1.15, 1.30, 1.55),
            sky_top: Vec3::new(0.32, 0.40, 0.52),
            sky_bot: Vec3::new(0.11, 0.12, 0.14),
        },
        PreviewLightPreset::Outdoor => LightRig {
            key_dir: Vec3::new(0.62, 0.68, 0.38).normalize(),
            key_col: Vec3::new(3.2, 2.95, 2.55),
            fill_dir: Vec3::new(-0.5, 0.65, -0.45).normalize(),
            fill_col: Vec3::new(0.75, 1.05, 1.48),
            rim_dir: Vec3::new(-0.6, 0.25, -0.75).normalize(),
            rim_col: Vec3::new(0.65, 0.80, 0.95),
            sky_top: Vec3::new(0.45, 0.66, 0.95),
            sky_bot: Vec3::new(0.22, 0.20, 0.16),
        },
        PreviewLightPreset::WarmKey => LightRig {
            key_dir: Vec3::new(0.70, 0.42, 0.56).normalize(),
            key_col: Vec3::new(3.1, 2.25, 1.55),
            fill_dir: Vec3::new(-0.65, 0.45, 0.55).normalize(),
            fill_col: Vec3::new(0.50, 0.68, 0.98),
            rim_dir: Vec3::new(-0.20, 0.60, -0.78).normalize(),
            rim_col: Vec3::new(1.35, 0.95, 0.72),
            sky_top: Vec3::new(0.28, 0.25, 0.30),
            sky_bot: Vec3::new(0.12, 0.09, 0.08),
        },
        PreviewLightPreset::Rim => LightRig {
            key_dir: Vec3::new(0.30, 0.48, 0.82).normalize(),
            key_col: Vec3::new(1.15, 1.20, 1.32),
            fill_dir: Vec3::new(-0.80, 0.25, 0.25).normalize(),
            fill_col: Vec3::new(0.35, 0.52, 0.82),
            rim_dir: Vec3::new(-0.45, 0.62, -0.64).normalize(),
            rim_col: Vec3::new(2.85, 3.10, 3.60),
            sky_top: Vec3::new(0.16, 0.22, 0.32),
            sky_bot: Vec3::new(0.06, 0.07, 0.09),
        },
    }
}

#[derive(Clone, Copy)]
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

#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_mesh(
    fb: &mut Framebuffer,
    cam: &CameraMatrices,
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
    material: &MaterialAsset,
    textures: &MaterialTextures,
    mode: AssetPreviewMode,
    light: PreviewLightPreset,
) {
    let rig = light_rig(light);
    let double_sided = material.flags.contains(MaterialFlags::DOUBLE_SIDED)
        || material.shading == ShadingModel::FOLIAGE;
    let needs_normal = !matches!(mode, AssetPreviewMode::Albedo | AssetPreviewMode::UvChecker);
    let needs_albedo = mode != AssetPreviewMode::UvChecker || material.alpha_cutoff > 0.0;
    let w = fb.width as f32;
    let h = fb.height as f32;
    let wi = fb.width as i32;
    let hi = fb.height as i32;

    // Pre-transform vertices once per frame so shared vertices avoid repeated Mat4 multiplies.
    let vcount = positions.len();
    let mut clips = Vec::with_capacity(vcount);
    for &p in positions {
        clips.push(cam.view_proj * Vec4::new(p[0], p[1], p[2], 1.0));
    }

    let mut clipped = [[ClipVert {
        clip: Vec4::ZERO,
        pos: Vec3::ZERO,
        normal: Vec3::Y,
        uv: Vec2::ZERO,
    }; 3]; 2];

    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= vcount || i1 >= vcount || i2 >= vcount {
            continue;
        }
        let raw_tri = [
            ClipVert {
                clip: clips[i0],
                pos: Vec3::from_array(positions[i0]),
                normal: Vec3::from_array(normals.get(i0).copied().unwrap_or([0.0, 1.0, 0.0])),
                uv: Vec2::from_array(uvs.get(i0).copied().unwrap_or([0.0, 0.0])),
            },
            ClipVert {
                clip: clips[i1],
                pos: Vec3::from_array(positions[i1]),
                normal: Vec3::from_array(normals.get(i1).copied().unwrap_or([0.0, 1.0, 0.0])),
                uv: Vec2::from_array(uvs.get(i1).copied().unwrap_or([0.0, 0.0])),
            },
            ClipVert {
                clip: clips[i2],
                pos: Vec3::from_array(positions[i2]),
                normal: Vec3::from_array(normals.get(i2).copied().unwrap_or([0.0, 1.0, 0.0])),
                uv: Vec2::from_array(uvs.get(i2).copied().unwrap_or([0.0, 0.0])),
            },
        ];
        let clipped_count = clip_triangle_near(raw_tri, &mut clipped);
        for sub in &clipped[..clipped_count] {
            let (c0, c1, c2) = (sub[0].clip, sub[1].clip, sub[2].clip);
            if c0.w <= 1e-4 || c1.w <= 1e-4 || c2.w <= 1e-4 {
                continue;
            }
            let (iw0, iw1, iw2) = (1.0 / c0.w, 1.0 / c1.w, 1.0 / c2.w);
            let ndc0 = c0.truncate() * iw0;
            let ndc1 = c1.truncate() * iw1;
            let ndc2 = c2.truncate() * iw2;

            let s0 = Vec2::new((ndc0.x * 0.5 + 0.5) * w, (0.5 - ndc0.y * 0.5) * h);
            let s1 = Vec2::new((ndc1.x * 0.5 + 0.5) * w, (0.5 - ndc1.y * 0.5) * h);
            let s2 = Vec2::new((ndc2.x * 0.5 + 0.5) * w, (0.5 - ndc2.y * 0.5) * h);

            let area = edge_fn(s0, s1, s2);
            if area.abs() < 1e-4 {
                continue;
            }
            // In Y-down screen space, right-handed CCW front faces have positive signed area.
            let backfacing = area < 0.0;
            if backfacing && !double_sided {
                continue;
            }
            let inv_area = 1.0 / area;

            let min_x = s0.x.min(s1.x).min(s2.x).floor().max(0.0) as i32;
            let max_x = s0.x.max(s1.x).max(s2.x).ceil().min((wi - 1) as f32) as i32;
            let min_y = s0.y.min(s1.y).min(s2.y).floor().max(0.0) as i32;
            let max_y = s0.y.max(s1.y).max(s2.y).ceil().min((hi - 1) as f32) as i32;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let (p0, p1, p2) = (sub[0].pos, sub[1].pos, sub[2].pos);
            let (n0, n1, n2) = (sub[0].normal, sub[1].normal, sub[2].normal);
            let (uv0, uv1, uv2) = (sub[0].uv, sub[1].uv, sub[2].uv);

            // Per-triangle tangent frame only when normal-map shading is active.
            let tangent = if needs_normal && textures.normal.is_some() {
                compute_tangent(p1 - p0, p2 - p0, uv1 - uv0, uv2 - uv0)
            } else {
                Vec3::X
            };
            let wire_edge_scale = if mode == AssetPreviewMode::Wireframe {
                let e0 = (s2 - s1).length().max(1.0);
                let e1 = (s0 - s2).length().max(1.0);
                let e2 = (s1 - s0).length().max(1.0);
                Vec3::new(area.abs() / e0, area.abs() / e1, area.abs() / e2)
            } else {
                Vec3::ZERO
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

                    // Perspective-correct attribute interpolation.
                    let inv_w = w0 * iw0 + w1 * iw1 + w2 * iw2;
                    let b0 = (w0 * iw0) / inv_w;
                    let b1 = (w1 * iw1) / inv_w;
                    let b2 = 1.0 - b0 - b1;
                    let uv = uv0 * b0 + uv1 * b1 + uv2 * b2;

                    let base_col = if needs_albedo {
                        let (col, alpha) = sample_albedo(material, textures, uv);
                        if material.alpha_cutoff > 0.0 && alpha < material.alpha_cutoff {
                            continue;
                        }
                        col
                    } else {
                        Vec3::ZERO
                    };
                    fb.depth[idx] = z;

                    let mut color = match mode {
                        AssetPreviewMode::Albedo => base_col,
                        AssetPreviewMode::UvChecker => eval_uv_checker(uv),
                        AssetPreviewMode::Normals
                        | AssetPreviewMode::Shaded
                        | AssetPreviewMode::Wireframe => {
                            let mut n = (n0 * b0 + n1 * b1 + n2 * b2).normalize_or(Vec3::Y);
                            if backfacing {
                                n = -n;
                            }
                            if let Some(ntex) = &textures.normal {
                                let ns = sample_tex_bilinear(ntex, uv);
                                let tn = Vec3::new(
                                    ns.x * 2.0 - 1.0,
                                    ns.y * 2.0 - 1.0,
                                    (ns.z * 2.0 - 1.0).max(0.05),
                                )
                                .normalize_or(Vec3::Z);
                                let t = (tangent - n * tangent.dot(n)).normalize_or(Vec3::X);
                                let b = n.cross(t).normalize_or(Vec3::Z);
                                n = (t * tn.x + b * tn.y + n * tn.z).normalize_or(n);
                            }
                            if mode == AssetPreviewMode::Normals {
                                n * 0.5 + Vec3::splat(0.5)
                            } else {
                                let world_p = p0 * b0 + p1 * b1 + p2 * b2;
                                let view_dir = (cam.eye - world_p).normalize_or(Vec3::Z);
                                shade_pbr(material, textures, uv, base_col, n, view_dir, &rig)
                            }
                        }
                    };

                    if mode == AssetPreviewMode::Wireframe {
                        let d_edge = (w0 * wire_edge_scale.x)
                            .min(w1 * wire_edge_scale.y)
                            .min(w2 * wire_edge_scale.z);
                        let wire = (1.0 - (d_edge / 1.15).clamp(0.0, 1.0)).powi(2);
                        color = color.lerp(Vec3::new(0.45, 0.85, 1.0), wire * 0.78);
                    }

                    let out =
                        if matches!(mode, AssetPreviewMode::Shaded | AssetPreviewMode::Wireframe) {
                            aces_tonemap(color)
                        } else {
                            color.clamp(Vec3::ZERO, Vec3::ONE)
                        };
                    fb.bgra[idx * 4..idx * 4 + 4].copy_from_slice(&linear_to_bgra(out));
                }
            }
        }
    }
}

fn sample_albedo(
    material: &MaterialAsset,
    textures: &MaterialTextures,
    uv: Vec2,
) -> (Vec3, f32) {
    let mut base = Vec3::new(
        material.base_color[0],
        material.base_color[1],
        material.base_color[2],
    );
    let mut alpha = material.base_color[3];
    if material.flags.contains(MaterialFlags::VERTEX_PALETTE) {
        let ao = uv.x.clamp(0.22, 1.0);
        let cls = uv.y.clamp(0.0, 1.0);
        let sec = Vec3::from_array(material.vertex_palette_secondary);
        let tip_blend = material.vertex_palette_tip_blend.clamp(0.0, 1.0);
        let tip = (base * 1.20).lerp(Vec3::from_array(material.vertex_palette_tip), tip_blend);
        let c = if material.shading == ShadingModel::TOON {
            let t = engine_core::smoothstep_range(0.45, 0.98, cls) * tip_blend;
            base.lerp(sec, 0.25).lerp(tip, t)
        } else if cls < 0.25 {
            sec
        } else {
            base.lerp(tip, engine_core::smoothstep_range(0.74, 0.98, cls))
        };
        base = c * ao;
    } else if let Some(tex) = &textures.albedo {
        let s = sample_tex_bilinear(tex, uv);
        base *= Vec3::new(s.x, s.y, s.z);
        alpha *= s.w;
    }
    (base, alpha)
}

fn shade_pbr(
    material: &MaterialAsset,
    textures: &MaterialTextures,
    uv: Vec2,
    albedo: Vec3,
    n: Vec3,
    v: Vec3,
    rig: &LightRig,
) -> Vec3 {
    let emissive = Vec3::from_array(material.emissive);
    if material.shading == ShadingModel::EMITTER {
        return emissive.max(albedo * 1.4);
    }

    let mut metallic = material.metallic.clamp(0.0, 1.0);
    let mut roughness = material.roughness.clamp(0.06, 0.99);
    let mut ao = 1.0f32;
    if let Some(orm) = &textures.orm {
        let s = sample_tex_bilinear(orm, uv);
        ao = s.x.clamp(0.2, 1.0);
        roughness = (roughness * s.y).clamp(0.06, 0.99);
        metallic = (metallic * s.z).clamp(0.0, 1.0);
    }

    let ndotv = n.dot(v).max(1e-4);
    let f0 = Vec3::splat(0.04).lerp(albedo, metallic);
    let kd_base = (1.0 - metallic) * albedo / std::f32::consts::PI;

    let mut direct = Vec3::ZERO;
    for (l_dir, l_col) in [
        (rig.key_dir, rig.key_col),
        (rig.fill_dir, rig.fill_col),
        (rig.rim_dir, rig.rim_col),
    ] {
        let ndotl = n.dot(l_dir);
        if material.shading == ShadingModel::TOON {
            let band = ((ndotl * 0.5 + 0.5) * 3.0).floor() / 3.0;
            let smooth = (ndotl.max(0.0) * 0.45 + band * 0.55).clamp(0.08, 1.0);
            direct += albedo * l_col * (smooth * 0.36);
            continue;
        }
        if ndotl <= 0.0 {
            if material.shading == ShadingModel::FOLIAGE {
                let wrap = (-ndotl).max(0.0) * 0.25;
                direct += kd_base * l_col * wrap;
            }
            continue;
        }
        let h = (v + l_dir).normalize_or(n);
        let ndoth = n.dot(h).max(0.0);
        let vdoth = v.dot(h).max(0.0);

        let a = roughness * roughness;
        let a2 = a * a;
        let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
        let d = a2 / (std::f32::consts::PI * denom * denom).max(1e-5);
        let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
        let g = (ndotv / (ndotv * (1.0 - k) + k)) * (ndotl / (ndotl * (1.0 - k) + k));
        let f = f0 + (Vec3::ONE - f0) * (1.0 - vdoth).powi(5);
        let spec = (d * g) * f / (4.0 * ndotv * ndotl).max(1e-4);
        let diff = (Vec3::ONE - f) * kd_base;
        direct += (diff + spec) * l_col * ndotl;
    }

    // Procedural studio hemisphere IBL (diffuse + roughness-filtered specular reflection).
    let hemi = (n.y * 0.5 + 0.5).clamp(0.0, 1.0);
    let env_diff = rig.sky_bot.lerp(rig.sky_top, hemi);
    let r_dir = (-v).reflect(n);
    let r_hemi = (r_dir.y * 0.5 + 0.5).clamp(0.0, 1.0);
    let env_spec = rig
        .sky_bot
        .lerp(rig.sky_top * 1.45, r_hemi.powf(1.0 + (1.0 - roughness) * 2.5));
    let fresnel_ibl = f0 + (Vec3::splat(1.0 - roughness).max(f0) - f0) * (1.0 - ndotv).powi(5);
    let ibl = ((1.0 - metallic) * albedo * env_diff + fresnel_ibl * env_spec * (1.0 - roughness * 0.55)) * ao;

    direct + ibl + emissive
}

fn eval_uv_checker(uv: Vec2) -> Vec3 {
    let u = (uv.x.rem_euclid(1.0) * 8.0).floor() as i32;
    let v = (uv.y.rem_euclid(1.0) * 8.0).floor() as i32;
    let odd = (u + v) & 1 != 0;
    let base = if odd {
        Vec3::new(0.82, 0.86, 0.90)
    } else {
        Vec3::new(0.18, 0.24, 0.34)
    };
    Vec3::new(
        base.x * (0.65 + 0.35 * uv.x.rem_euclid(1.0)),
        base.y * (0.65 + 0.35 * uv.y.rem_euclid(1.0)),
        base.z,
    )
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

fn sample_tex_bilinear(tex: &TextureAsset, uv: Vec2) -> Vec4 {
    if tex.width == 0 || tex.height == 0 || tex.rgba8.len() < (tex.width * tex.height * 4) as usize
    {
        return Vec4::ONE;
    }
    let u = uv.x.rem_euclid(1.0) * tex.width as f32 - 0.5;
    let v = uv.y.rem_euclid(1.0) * tex.height as f32 - 0.5;
    let x0 = u.floor() as i32;
    let y0 = v.floor() as i32;
    let fx = u - x0 as f32;
    let fy = v - y0 as f32;
    let w = tex.width as i32;
    let h = tex.height as i32;
    let fetch = |x: i32, y: i32| -> Vec4 {
        let xi = x.rem_euclid(w) as usize;
        let yi = y.rem_euclid(h) as usize;
        let i = (yi * tex.width as usize + xi) * 4;
        let a = tex.rgba8[i + 3] as f32 * (1.0 / 255.0);
        if tex.srgb {
            Vec4::new(
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i]),
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i + 1]),
                crate::bcn::srgb_u8_to_linear(tex.rgba8[i + 2]),
                a,
            )
        } else {
            Vec4::new(
                tex.rgba8[i] as f32 * (1.0 / 255.0),
                tex.rgba8[i + 1] as f32 * (1.0 / 255.0),
                tex.rgba8[i + 2] as f32 * (1.0 / 255.0),
                a,
            )
        }
    };
    let c00 = fetch(x0, y0);
    let c10 = fetch(x0 + 1, y0);
    let c01 = fetch(x0, y0 + 1);
    let c11 = fetch(x0 + 1, y0 + 1);
    c00.lerp(c10, fx).lerp(c01.lerp(c11, fx), fy)
}

#[inline]
fn aces_tonemap(x: Vec3) -> Vec3 {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + Vec3::splat(b))) / (x * (c * x + Vec3::splat(d)) + Vec3::splat(e)))
        .clamp(Vec3::ZERO, Vec3::ONE)
}

#[inline]
pub(super) fn linear_to_bgra(c: Vec3) -> [u8; 4] {
    [
        crate::bcn::linear_to_srgb_u8(c.z),
        crate::bcn::linear_to_srgb_u8(c.y),
        crate::bcn::linear_to_srgb_u8(c.x),
        255,
    ]
}

#[inline]
fn linear_from_bgra(p: [u8; 4]) -> Vec3 {
    Vec3::new(
        crate::bcn::srgb_u8_to_linear(p[2]),
        crate::bcn::srgb_u8_to_linear(p[1]),
        crate::bcn::srgb_u8_to_linear(p[0]),
    )
}
