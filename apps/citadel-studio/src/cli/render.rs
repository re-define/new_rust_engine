use super::parse::{enum_arg, value};
use super::{AntiAliasing, Options, ParseFlags};
use anyhow::{Result, bail};
use engine_render_api::reconstruction::ReconstructionQuality as Quality;
use engine_render_api::{
    CameraExposure, CloudMode, DenoiseMode, DirectMode, IndirectMode, LightSamples, LocalShadows,
    ParticleMode, PcgMode, RadianceMode, RayAccelBackend, RayWind, ReflectionCache, SecondaryRays,
    ShadowMode, SurfaceMode,
};

impl Options {
    pub(super) fn parse_render_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
        flags: &mut ParseFlags,
    ) -> Result<bool> {
        Ok(self.parse_lighting_flag(flag, args)?
            || self.parse_surface_and_aa_flag(flag, args, flags)?
            || self.parse_environment_flag(flag, args)?)
    }

    fn parse_lighting_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
    ) -> Result<bool> {
        let r = &mut self.render;
        match flag {
            "--rays" => {
                r.rays = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", SecondaryRays::Auto),
                        ("mega", SecondaryRays::Mega),
                        ("hardware", SecondaryRays::Hardware),
                        ("screen", SecondaryRays::Screen),
                    ],
                )?;
            }
            "--local-shadows" => {
                r.local_shadows = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", LocalShadows::Auto),
                        ("mega", LocalShadows::Mega),
                        ("contact", LocalShadows::Contact),
                        ("off", LocalShadows::Off),
                    ],
                )?;
            }
            "--shadows" => {
                r.shadow = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", ShadowMode::Auto),
                        ("mega", ShadowMode::Mega),
                        ("vsm", ShadowMode::Vsm),
                        ("off", ShadowMode::Off),
                    ],
                )?;
            }
            "--light-samples" => {
                r.light_samples = enum_arg(
                    args,
                    flag,
                    &[
                        ("1", LightSamples::One),
                        ("2", LightSamples::Two),
                        ("4", LightSamples::Four),
                    ],
                )?;
            }
            "--direct" => {
                r.direct = enum_arg(
                    args,
                    flag,
                    &[
                        ("mega", DirectMode::Mega),
                        ("mega-full", DirectMode::MegaFull),
                        ("clustered", DirectMode::Clustered),
                    ],
                )?;
            }
            "--gi" => {
                r.indirect = enum_arg(
                    args,
                    flag,
                    &[
                        ("gi12", IndirectMode::Gi12),
                        ("irradiance", IndirectMode::Irradiance),
                        ("ibl", IndirectMode::Ibl),
                    ],
                )?;
            }
            "--ray-wind" => {
                r.ray_wind = enum_arg(
                    args,
                    flag,
                    &[("near", RayWind::Near), ("static", RayWind::Static)],
                )?;
            }
            "--ray-backend" => {
                r.ray_backend = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", RayAccelBackend::Auto),
                        ("khr-tlas", RayAccelBackend::KhrTlas),
                        ("khr", RayAccelBackend::StandardKhr),
                    ],
                )?;
            }
            "--radiance-cache" => {
                r.radiance_cache = enum_arg(
                    args,
                    flag,
                    &[
                        ("auto", RadianceMode::Auto),
                        ("world", RadianceMode::World),
                        ("directional", RadianceMode::Directional),
                        ("off", RadianceMode::Off),
                    ],
                )?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_surface_and_aa_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
        flags: &mut ParseFlags,
    ) -> Result<bool> {
        let r = &mut self.render;
        match flag {
            "--reflection-resampling" => {
                r.reflection_resampling = enum_arg(args, flag, &[("on", true), ("off", false)])?;
            }
            "--reflection-cache" => {
                r.reflection_cache = enum_arg(
                    args,
                    flag,
                    &[
                        ("shared", ReflectionCache::Shared),
                        ("request", ReflectionCache::Request),
                        ("off", ReflectionCache::Off),
                    ],
                )?;
            }
            "--reflections" | "--transmission" => {
                let source = enum_arg(
                    args,
                    flag,
                    &[
                        ("hybrid", SurfaceMode::Hybrid),
                        ("screen", SurfaceMode::Screen),
                        ("off", SurfaceMode::Off),
                    ],
                )?;
                if flag == "--reflections" {
                    r.reflections = source;
                } else {
                    r.transmission = source;
                }
            }
            "--aa" => {
                flags.aa = Some(enum_arg(
                    args,
                    flag,
                    &[
                        ("taa", AntiAliasing::Taa),
                        ("dlaa", AntiAliasing::Dlaa),
                        ("dlss", AntiAliasing::Dlss),
                    ],
                )?);
            }
            "--dlss-quality" => {
                flags.scaling = Some(enum_arg(
                    args,
                    flag,
                    &[
                        ("quality", Quality::Quality),
                        ("balanced", Quality::Balanced),
                        ("performance", Quality::Performance),
                        ("ultra-performance", Quality::UltraPerformance),
                    ],
                )?);
            }
            "--denoise" => {
                (r.denoise, flags.rr) = enum_arg(
                    args,
                    flag,
                    &[
                        ("temporal", (DenoiseMode::RelaxAtrous, false)),
                        ("off", (DenoiseMode::Off, false)),
                        ("rr", (DenoiseMode::RelaxAtrous, true)),
                    ],
                )?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn parse_environment_flag(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
    ) -> Result<bool> {
        let r = &mut self.render;
        match flag {
            "--clouds" => {
                r.clouds = enum_arg(
                    args,
                    flag,
                    &[
                        ("scene", CloudMode::Scene),
                        ("clear", CloudMode::Clear),
                        ("overcast", CloudMode::Overcast),
                    ],
                )?;
                self.overrides.clouds = Some(r.clouds);
            }
            "--exposure" => {
                r.exposure = match value::<String>(args, flag)?.as_str() {
                    "auto" => CameraExposure::Auto,
                    "fixed" => CameraExposure::Fixed {
                        gain_ev: value(args, flag)?,
                    },
                    "physical" => CameraExposure::Physical {
                        aperture: value(args, flag)?,
                        shutter_s: value(args, flag)?,
                        iso: value(args, flag)?,
                    },
                    _ => bail!(
                        "--exposure expects auto, fixed <gain-ev> or physical <f-number> <seconds> <iso>"
                    ),
                };
                r.exposure.gain_ev(0.)?;
            }
            "--particles" => {
                r.particles = enum_arg(
                    args,
                    flag,
                    &[
                        ("fireflies", ParticleMode::Fireflies),
                        ("snow", ParticleMode::Snow),
                        ("off", ParticleMode::Off),
                    ],
                )?;
                self.overrides.particles = Some(r.particles);
            }
            "--pcg" => {
                r.pcg = enum_arg(
                    args,
                    flag,
                    &[
                        ("scatter", PcgMode::Scatter),
                        ("grid", PcgMode::Grid),
                        ("off", PcgMode::Off),
                    ],
                )?;
                self.overrides.pcg = Some(r.pcg);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
