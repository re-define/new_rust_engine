//! Scene parameters and the camera-relative weather coordinates sent to the GPU.
use crate::{CloudMode, RenderConfig};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use glam::DVec3;

/// Scene-linear physical sky atmosphere, aerial perspective, and cloud layer parameters.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuAtmosphereParams {
    /// rgb: night horizon airglow tint, w: 3D aerial perspective weight (0..1)
    pub aerial_and_airglow: [f32; 4],
    /// Horizontal visibility start/end in metres, extra visibility aloft,
    /// and night airglow radiance. A zero interval disables the effect.
    pub horizon_haze: [f32; 4],
    /// Base altitude and depth in metres, fractional coverage, vertical optical depth.
    pub cloud_layer: [f32; 4],
    /// Horizontal advection in m/s (X,Z), repeat distance in metres, single scattering albedo.
    pub cloud_wind: [f32; 4],
    /// x: ground_altitude_km, yzw: reserved
    pub atmosphere_globals: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuAtmosphereParams>() == 80);

/// 112-byte scene-agnostic Stylized Rendering, Saturated Penumbra Post-Process
/// (`M_PP_SaturatedPenumbra`), and Ramp-Driven Stylized Sky & Cloud parameter collection.
/// Defaults to all-zero strengths (100% disabled, zero overhead on photoreal PBR scenes).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuStylizedParams {
    /// x: penumbra_strength (0 = disabled, 0.8..2.8 typical),
    /// y: penumbra_center (0.35),
    /// z: penumbra_area_size (0.22),
    /// w: penumbra_area_soft (0.60)
    pub penumbra_params: [f32; 4],
    /// rgb: penumbra terminator saturation/hue ramp color, w: light_range (0.4..1.6)
    pub penumbra_color_range: [f32; 4],
    /// rgb: cool stylized shadow tint, w: stylized_sky_strength (0 = physical, 1 = stylized)
    pub shadow_tint_sky: [f32; 4],
    /// rgb: stylized zenith sky color, w: stylized cumulus cloud coverage (0..1)
    pub sky_zenith_cloud: [f32; 4],
    /// rgb: stylized horizon sky & mist color, w: stylized horizon haze strength (0..1)
    pub sky_horizon_haze: [f32; 4],
    /// rgb: sunlit cloud ramp color (`CA_Ramp` high end), w: cumulus tower puffiness (0.4..1.5)
    pub cloud_lit_params: [f32; 4],
    /// rgb: backlit/cavity cloud ramp color (`CA_Ramp` low end), w: cloud horizontal drift
    pub cloud_shadow_drift: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuStylizedParams>() == 112);

impl GpuStylizedParams {
    pub fn penumbra_enabled(&self) -> bool {
        self.penumbra_params[0] > 0.001
    }
}

impl Default for GpuStylizedParams {
    fn default() -> Self {
        Self {
            penumbra_params: [0.0, 0.35, 0.22, 0.60],
            penumbra_color_range: [1.0, 1.0, 1.0, 0.65],
            shadow_tint_sky: [0.65, 0.78, 1.12, 0.0],
            sky_zenith_cloud: [0.10, 0.32, 0.78, 0.0],
            sky_horizon_haze: [0.65, 0.86, 0.96, 0.0],
            cloud_lit_params: [1.0, 0.98, 0.94, 1.0],
            cloud_shadow_drift: [0.30, 0.44, 0.68, 0.0],
        }
    }
}

impl Default for GpuAtmosphereParams {
    fn default() -> Self {
        Self {
            aerial_and_airglow: [0.75, 0.84, 0.92, 0.36],
            horizon_haze: [0.; 4],
            cloud_layer: [1250., 320., 0., 1.6],
            cloud_wind: [4., 1., 6200., 0.95],
            atmosphere_globals: [0.18, 0.0, 0.0, 0.0],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct AtmosphereFrame {
    pub params: GpuAtmosphereParams,
    pub origin: [f32; 2],
    pub slot: u32,
    pub key: u32,
}

impl RenderConfig {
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
    pub fn atmosphere_frame(
        &self,
        eye: DVec3,
        seconds: f64,
        slot: u32,
        key: u32,
    ) -> Result<AtmosphereFrame> {
        let mut params = self.atmosphere;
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
    pub fn revision(&self) -> u32 {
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
        config.options.clouds = CloudMode::Overcast;
        config.atmosphere.cloud_wind = [5., -2., 4096., 0.9];
        let eye = DVec3::new(-68719476736.125, 0., 13958643712.75);
        let a = config.atmosphere_frame(eye, 0., 4, 0)?;
        let b = config.atmosphere_frame(eye + DVec3::new(5. + 4096., 0., -2.), 1., 4, 0)?;
        assert_eq!(a.origin, b.origin);
        assert!(a.origin[0] > 0.999 && a.origin[0] < 1.);
        assert_eq!(a.revision(), b.revision());
        assert!(config.clouds_enabled());
        config.options.clouds = CloudMode::Clear;
        let clear = config.atmosphere_frame(eye, 0., 4, 0)?;
        assert!(!config.clouds_enabled());
        assert_ne!(clear.revision(), a.revision());
        assert_eq!(clear.params.cloud_layer[2], 0.);
        config.atmosphere.cloud_wind[2] = 0.;
        assert!(config.atmosphere_frame(eye, 0., 4, 0).is_err());
        Ok(())
    }
}
