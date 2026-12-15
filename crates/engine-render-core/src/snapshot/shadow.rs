//! One receiver-to-light basis for the far projection, near clipmaps,
//! shadow rays and fog. Celestial data still describes the physical sky.
use super::{CameraSnapshot, GpuLight, GpuVsmFrame, VSM_PAGE_WIDTHS};
use glam::{Mat4, Vec3, Vec4};

pub(crate) struct ShadowView<'a> {
    camera: &'a CameraSnapshot,
    basis: Mat4,
    pub direction_radius: Vec4,
}

impl<'a> ShadowView<'a> {
    pub fn new(camera: &'a CameraSnapshot, primary: Option<&GpuLight>) -> Self {
        let fallback = if camera.sun_toward_sky.y >= 0.0 {
            camera.sun_toward_sky
        } else {
            camera.moon_toward_sky
        };
        // The directional component stores the outgoing ray direction.
        let direction = primary
            .and_then(|l| (-Vec3::from_slice(&l.dir_and_type)).try_normalize())
            .or_else(|| fallback.try_normalize())
            .unwrap_or(Vec3::Y);
        let disk = primary.map_or(0., |l| l.shape_params[0].clamp(0., 30.).to_radians().tan());
        let axis = if direction.y.abs() > 0.98 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let right = axis.cross(direction).normalize();
        let up = direction.cross(right).normalize();
        let basis = Mat4::from_cols(
            right.extend(0.),
            up.extend(0.),
            direction.extend(0.),
            Vec4::W,
        )
        .transpose();
        Self {
            camera,
            basis,
            direction_radius: direction.extend(disk),
        }
    }

    /// Camera-relative reverse Z. Snap in f64 along the two directions on
    /// the shadow plane, independent of the distance from the world origin.
    pub fn far_projection(&self) -> Mat4 {
        let half = 720.0_f32;
        let near = 1.0;
        let far = 1250.0;
        let eye_distance = 460.0;
        let texel = f64::from(2. * half) / f64::from(crate::layout::FAR_SHADOW_RES);
        let eye = self.camera.world_pos;
        let target = self.camera.target;
        let offset = |row: Vec4| {
            let axis = row.truncate().as_dvec3();
            (eye.dot(axis) - (target.dot(axis) / texel).round() * texel) as f32
        };
        let mut view = self.basis;
        view.w_axis = Vec4::new(
            offset(view.row(0)),
            offset(view.row(1)),
            (eye - target).dot(self.direction_radius.truncate().as_dvec3()) as f32 - eye_distance,
            1.,
        );
        let proj = Mat4::from_cols_array_2d(&[
            [1.0 / half, 0.0, 0.0, 0.0],
            [0.0, -1.0 / half, 0.0, 0.0],
            [0.0, 0.0, 1.0 / (far - near), 0.0],
            [0.0, 0.0, far / (far - near), 1.0],
        ]);
        proj * view
    }

    pub fn clipmaps(&self) -> GpuVsmFrame {
        let camera = self.camera;
        let r = self.basis.row(0).truncate();
        let u = self.basis.row(1).truncate();
        let l = self.direction_radius.truncate();
        // Snap clipmap pages before converting camera-relative positions to f32.
        let dir_to_target = (camera.target - camera.world_pos)
            .as_vec3()
            .clamp_length_max(32.0);
        let vsm_center_w = camera.world_pos + dir_to_target.as_dvec3();
        let r_d = r.as_dvec3();
        let u_d = u.as_dvec3();
        let l_d = l.as_dvec3();
        let center_lx = vsm_center_w.dot(r_d);
        let center_ly = vsm_center_w.dot(u_d);
        let focus_sun_z = camera.target.dot(l_d) as f32;

        // Camera motion can reuse absolute light pages. A change in quantized
        // light direction invalidates all static depths in the old projection.
        let qx = (l.x * 4096.0).round() as i32;
        let qy = (l.y * 4096.0).round() as i32;
        let qz = (l.z * 4096.0).round() as i32;
        let light_hash = (qx.wrapping_mul(73_856_093)
            ^ qy.wrapping_mul(19_349_663)
            ^ qz.wrapping_mul(83_492_791))
            | 1;

        let mut levels = [[0i32; 4]; VSM_PAGE_WIDTHS.len()];
        for (idx, &pw) in VSM_PAGE_WIDTHS.iter().enumerate() {
            let pw_d = pw as f64;
            let ox = (center_lx / pw_d).floor() as i32 - 4;
            let oy = (center_ly / pw_d).floor() as i32 - 4;
            levels[idx] = [ox, oy, pw.to_bits() as i32, light_hash];
        }

        GpuVsmFrame {
            world_to_sun: self.basis.to_cols_array_2d(),
            levels,
            limits: [8, 128, 256, crate::PageBudgets::default().shadow_updates],
            view_center: [center_lx as f32, center_ly as f32, focus_sun_z, focus_sun_z],
            cascade_params: [380.0, 820.0, 460.0, 1250.0],
        }
    }
}
