//! Continuous 24-hour celestial ephemeris matching `render_lab/src/experiments/citadel/day_night.rs`.

use glam::{Quat, Vec3};
use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug)]
pub struct CelestialFrame {
    pub hour: f32,
    pub phase: &'static str,
    pub true_sun_dir: Vec3,
    pub true_moon_dir: Vec3,
    pub key_toward_sky: Vec3,
    pub key_color: [f32; 3],
    pub key_intensity_scale: f32,
    pub sky_fill_color: [f32; 3],
    pub sky_fill_intensity_scale: f32,
    pub beacon_intensity_scale: f32,
    pub exposure_ev: f32,
    pub wind_strength: f32,
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn sample_celestial(hour: f32) -> CelestialFrame {
    let h = hour.rem_euclid(24.0);
    let theta = (h - 6.0) * (TAU / 24.0);
    let (s, c) = theta.sin_cos();

    let tilt = 26.0_f32.to_radians();
    let base = Vec3::new(c, s * tilt.cos(), -s * tilt.sin());
    let true_sun_dir = Quat::from_rotation_y(-22.0_f32.to_radians())
        .mul_vec3(base)
        .normalize();
    let true_moon_dir = -true_sun_dir;
    let sun_elev = true_sun_dir.y;

    let sun_above = sun_elev >= 0.0;
    let raw_key = if sun_above {
        true_sun_dir
    } else {
        true_moon_dir
    };
    let key_toward_sky = Vec3::new(raw_key.x, raw_key.y.max(0.10), raw_key.z).normalize();

    let sun_vis = smoothstep(0.0, 0.22, sun_elev);
    let high_sun = smoothstep(0.12, 0.72, sun_elev);
    let moon_vis = smoothstep(0.0, 0.22, -sun_elev);
    let twilight = (-((sun_elev - 0.02) / 0.14).powi(2)).exp();
    let night_t = 1.0 - smoothstep(-0.14, 0.16, sun_elev);

    let (key_color, key_intensity_scale) = if sun_above {
        let low_color = if h < 12.0 {
            Vec3::new(1.0, 0.56, 0.28)
        } else {
            Vec3::new(1.0, 0.48, 0.20)
        };
        let col = low_color.lerp(Vec3::new(1.0, 0.96, 0.89), high_sun);
        let intensity = 0.08 + sun_vis * (1.20 + 0.50 * high_sun);
        (col.to_array(), intensity)
    } else {
        let high_moon = smoothstep(0.22, 0.85, -sun_elev);
        let col = Vec3::new(0.56, 0.72, 1.0);
        let intensity = 0.06 + moon_vis * (0.22 + 0.10 * high_moon);
        (col.to_array(), intensity)
    };

    let base_sky = Vec3::new(0.16, 0.24, 0.48).lerp(
        Vec3::new(0.50, 0.74, 1.0),
        smoothstep(-0.08, 0.30, sun_elev),
    );
    let sky_fill_color = base_sky
        .lerp(Vec3::new(0.78, 0.48, 0.62), twilight * 0.65)
        .to_array();
    let sky_fill_intensity_scale = 0.20 + 0.35 * smoothstep(-0.14, 0.45, sun_elev);
    let beacon_intensity_scale = 0.55 + 1.45 * night_t;
    let ibl_exposure_offset = -0.35 * night_t;

    let phase = if twilight > 0.45 {
        if h < 12.0 { "Dawn" } else { "Sunset" }
    } else if sun_above {
        if h < 10.5 {
            "Morning"
        } else if h < 15.0 {
            "Noon"
        } else {
            "Golden Hour"
        }
    } else {
        "Astral Night"
    };

    CelestialFrame {
        hour: h,
        phase,
        true_sun_dir,
        true_moon_dir,
        key_toward_sky,
        key_color,
        key_intensity_scale,
        sky_fill_color,
        sky_fill_intensity_scale,
        beacon_intensity_scale,
        exposure_ev: -0.18 + ibl_exposure_offset,
        wind_strength: 1.10,
    }
}
