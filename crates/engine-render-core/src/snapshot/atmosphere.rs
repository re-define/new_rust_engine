//! Scene parameters and the camera-relative weather coordinates sent to the GPU.
use crate::{CloudMode, FogMode, RenderConfig};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use glam::DVec3;

/// Scene-linear atmosphere and low-altitude weather.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuAtmosphereParams {
    /// x: base_density, y: height_density, z: base_height_m, w: height_falloff
    pub fog_height_params: [f32; 4],
    /// Upper altitude of the uniform layer, falloff above it (1/m),
    /// maximum local path in metres and local-light phase asymmetry.
    pub fog_extent: [f32; 4],
    /// rgb: linear fog scattering albedo, w: 3D aerial perspective weight (0..1)
    pub fog_albedo_and_aerial: [f32; 4],
    /// x: band_center_y, y: band_half_height, z: dist_fade_start_m, w: dist_fade_end_m
    pub mist_band_params: [f32; 4],
    /// x: mist_density, y: ground_altitude_km, z: enable_fog (>0.5), w: hg_g
    pub mist_density_and_globals: [f32; 4],
    /// Horizontal visibility start/end in metres, extra visibility aloft,
    /// and night airglow radiance. A zero interval disables the effect.
    pub horizon_haze: [f32; 4],
    /// Base altitude and depth in metres, fractional coverage, vertical optical depth.
    pub cloud_layer: [f32; 4],
    /// Horizontal advection in m/s (X,Z), repeat distance in metres, single scattering albedo.
    pub cloud_wind: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuAtmosphereParams>() == 128);

impl Default for GpuAtmosphereParams {
    fn default() -> Self {
        Self {
            fog_height_params: [0.0, 0.00022, -4.0, 0.018],
            fog_extent: [0., 0., crate::layout::LIGHT_GRID_FAR_METRES as f32, 0.45],
            fog_albedo_and_aerial: [0.75, 0.84, 0.92, 0.36],
            mist_band_params: [0.0, 1.0, 0.0, 1.0],
            mist_density_and_globals: [0.0, 0.18, 1.0, 0.62],
            horizon_haze: [0.; 4],
            cloud_layer: [1250., 320., 0., 1.6],
            cloud_wind: [4., 1., 6200., 0.95],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct AtmosphereFrame {
    params: GpuAtmosphereParams,
    origin: [f32; 2],
    slot: u32,
    key: u32,
}
const _: () = assert!(std::mem::size_of::<AtmosphereFrame>() == 144);

impl RenderConfig {
    pub fn fog_enabled(&self) -> bool {
        self.options.fog == FogMode::Scene && self.atmosphere.mist_density_and_globals[2] > 0.5
    }
    pub fn clouds_enabled(&self) -> bool {
        match self.options.clouds {
            CloudMode::Clear => false,
            CloudMode::Overcast => true,
            CloudMode::Scene => {
                let [_, height, coverage, depth] = self.atmosphere.cloud_layer;
                height > 0. && coverage > 0. && depth > 0.
            }
        }
    }
    pub(crate) fn atmosphere_frame(
        &self,
        eye: DVec3,
        seconds: f64,
        slot: u32,
        key: u32,
    ) -> Result<AtmosphereFrame> {
        let mut params = self.atmosphere;
        if !self.fog_enabled() {
            params.mist_density_and_globals[2] = 0.;
        }
        if !self.clouds_enabled() {
            params.cloud_layer[2] = 0.;
        } else if self.options.clouds == CloudMode::Overcast {
            params.cloud_layer[1] = params.cloud_layer[1].max(120.);
            params.cloud_layer[2] = 1.;
            params.cloud_layer[3] = params.cloud_layer[3].max(3.);
        }
        ensure!(
            bytemuck::cast_slice::<_, f32>(std::slice::from_ref(&params))
                .iter()
                .all(|x| x.is_finite()),
            "non-finite atmosphere parameter"
        );
        ensure!(
            params.fog_extent[1] >= 0.
                && params.fog_extent[2] > 0.
                && params.fog_extent[3].abs() < 1.,
            "invalid height fog decay, range or phase"
        );
        let [vx, vz, period, albedo] = params.cloud_wind;
        ensure!(
            (0.0..=1.0).contains(&params.cloud_layer[2])
                && (0.0..=1.0).contains(&albedo)
                && period >= 1.
                && params.cloud_layer[1] >= 0.
                && params.cloud_layer[3] >= 0.,
            "invalid cloud layer, optical depth, repeat distance or albedo"
        );
        // Subtract advection before narrowing to f32. The texture is periodic,
        // so crossings of the world origin and partition boundaries need no reset.
        let phase = |p: f64, v: f32| {
            ((p - seconds * f64::from(v)) / f64::from(period)).rem_euclid(1.) as f32
        };
        Ok(AtmosphereFrame {
            params,
            origin: [phase(eye.x, vx), phase(eye.z, vz)],
            slot,
            key,
        })
    }
}

impl AtmosphereFrame {
    /// Natural advection stays continuous. A settings edit invalidates lighting history.
    pub(crate) fn revision(&self) -> u32 {
        bytemuck::cast_slice::<_, u32>(std::slice::from_ref(&self.params))
            .iter()
            .fold(2166136261, |h, &x| (h ^ x).wrapping_mul(16777619))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weather_is_periodic_after_double_precision_camera_rebasing() -> Result<()> {
        let mut config = RenderConfig::default();
        assert!(!config.clouds_enabled());
        assert!(!config.fog_enabled());
        config.options.fog = FogMode::Scene;
        config.options.clouds = CloudMode::Overcast;
        config.atmosphere.cloud_wind = [5., -2., 4096., 0.9];
        let eye = DVec3::new(-68719476736.125, 0., 13958643712.75);
        let a = config.atmosphere_frame(eye, 0., 4, 0)?;
        let b = config.atmosphere_frame(eye + DVec3::new(5. + 4096., 0., -2.), 1., 4, 0)?;
        assert_eq!(a.origin, b.origin);
        assert!(a.origin[0] > 0.999 && a.origin[0] < 1.);
        assert_eq!(a.revision(), b.revision());
        assert!(config.clouds_enabled() && config.fog_enabled());
        config.options.clouds = CloudMode::Clear;
        config.options.fog = FogMode::Off;
        let clear = config.atmosphere_frame(eye, 0., 4, 0)?;
        assert!(!config.clouds_enabled() && !config.fog_enabled());
        assert_ne!(clear.revision(), a.revision());
        assert_eq!(clear.params.cloud_layer[2], 0.);
        config.atmosphere.cloud_wind[2] = 0.;
        assert!(config.atmosphere_frame(eye, 0., 4, 0).is_err());
        Ok(())
    }
}
