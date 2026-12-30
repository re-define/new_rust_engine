//! Pure-CPU BGRA8 + Z-buffer framebuffer, orbit camera setup, and 3D wireframe/grid primitives
//! shared by mesh, shaderball, and skeleton asset previews.

use super::shading::{linear_from_bgra, linear_to_bgra};
use super::{PreviewCamera, PreviewLightPreset};
use glam::{Mat4, Vec3};

pub(super) struct Framebuffer {
    pub(super) width: u32,
    pub(super) height: u32,
    /// BGRA8 premultiplied/opaque pixels matching `gpui::RenderImage`.
    pub(super) bgra: Vec<u8>,
    pub(super) depth: Vec<f32>,
}

impl Framebuffer {
    fn new(width: u32, height: u32, light: PreviewLightPreset) -> Self {
        let w = width.clamp(64, 1024);
        let h = height.clamp(64, 1024);
        let count = (w as usize) * (h as usize);
        let mut bgra = vec![0u8; count * 4];
        let (top, bot) = match light {
            PreviewLightPreset::Studio => {
                (Vec3::new(0.11, 0.14, 0.19), Vec3::new(0.05, 0.06, 0.09))
            }
            PreviewLightPreset::Outdoor => {
                (Vec3::new(0.24, 0.36, 0.54), Vec3::new(0.12, 0.14, 0.17))
            }
            PreviewLightPreset::WarmKey => {
                (Vec3::new(0.16, 0.13, 0.12), Vec3::new(0.06, 0.05, 0.06))
            }
            PreviewLightPreset::Rim => (Vec3::new(0.05, 0.07, 0.11), Vec3::new(0.02, 0.03, 0.05)),
        };
        let row_bytes = (w as usize) * 4;
        for y in 0..h {
            let t = y as f32 / (h.max(2) - 1) as f32;
            let px = linear_to_bgra(top.lerp(bot, t));
            let row = (y as usize) * row_bytes;
            bgra[row..row + row_bytes].as_chunks_mut::<4>().0.fill(px);
        }
        Self {
            width: w,
            height: h,
            bgra,
            depth: vec![f32::INFINITY; count],
        }
    }

    #[inline]
    fn plot_blend(&mut self, x: i32, y: i32, z: f32, col: Vec3, alpha: f32) {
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

    /// Plot a depth-tested circular joint marker with slight depth bias so joint dots sit cleanly
    /// on top of their own bone endpoints while still occluding behind closer bones.
    pub(super) fn plot_joint_dot(&mut self, view_proj: Mat4, pos: Vec3, col: Vec3) {
        let clip = view_proj * pos.extend(1.0);
        if clip.w <= 1e-4 {
            return;
        }
        let ndc = clip.truncate() / clip.w;
        if !(0.0..=1.0).contains(&ndc.z) {
            return;
        }
        let sx = ((ndc.x * 0.5 + 0.5) * self.width as f32).round() as i32;
        let sy = ((0.5 - ndc.y * 0.5) * self.height as f32).round() as i32;
        let joint_z = (ndc.z - 1e-4).max(0.0);
        let px = linear_to_bgra(col);
        for dy in -2..=2 {
            for dx in -2..=2 {
                if dx * dx + dy * dy <= 5 {
                    let x = sx + dx;
                    let y = sy + dy;
                    if x >= 0 && y >= 0 && x < self.width as i32 && y < self.height as i32 {
                        let idx = (y as usize) * (self.width as usize) + (x as usize);
                        if joint_z <= self.depth[idx] {
                            self.depth[idx] = joint_z;
                            self.bgra[idx * 4..idx * 4 + 4].copy_from_slice(&px);
                        }
                    }
                }
            }
        }
    }
}

pub(super) struct CameraMatrices {
    pub(super) eye: Vec3,
    pub(super) view_proj: Mat4,
}

fn build_camera(center: Vec3, radius: f32, cam: PreviewCamera, aspect: f32) -> CameraMatrices {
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

pub(super) fn setup_scene(
    width: u32,
    height: u32,
    camera: PreviewCamera,
    light: PreviewLightPreset,
    show_grid: bool,
    bounds: (Vec3, f32, f32),
) -> (Framebuffer, CameraMatrices) {
    let (center, min_y, radius) = bounds;
    let mut fb = Framebuffer::new(width, height, light);
    let cam = build_camera(center, radius, camera, fb.width as f32 / fb.height as f32);
    if show_grid {
        draw_studio_grid(&mut fb, cam.view_proj, center, min_y, radius);
    }
    (fb, cam)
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

fn draw_studio_grid(fb: &mut Framebuffer, view_proj: Mat4, center: Vec3, min_y: f32, radius: f32) {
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
    let axis_len = half * 0.35;
    let origin = Vec3::new(center.x, y + 1e-4, center.z);
    draw_line_3d(
        fb,
        view_proj,
        origin,
        origin + Vec3::X * axis_len,
        Vec3::new(0.85, 0.22, 0.22),
        0.85,
    );
    draw_line_3d(
        fb,
        view_proj,
        origin,
        origin + Vec3::Y * axis_len,
        Vec3::new(0.22, 0.82, 0.30),
        0.85,
    );
    draw_line_3d(
        fb,
        view_proj,
        origin,
        origin + Vec3::Z * axis_len,
        Vec3::new(0.25, 0.50, 0.92),
        0.85,
    );
}
