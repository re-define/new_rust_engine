//! Blue hour into night. The moon and sun share one VSM directional caster.
use anyhow::Result;
use engine_core::EntityTags as T;
use engine_runtime::{
    SystemSpec,
    scene::{CelestialFrame, SceneBuilder, SceneClock},
};
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Vec3};

fn sample(hour: f32) -> CelestialFrame {
    let (s, c) = ((hour - 6.) * std::f32::consts::TAU / 24.).sin_cos();
    let sun = Vec3::new(c, s * 0.82, s * 0.55 - c * 0.28).normalize();
    let day = sun.y > 0.;
    let twilight = (sun.y * 3. + 0.45).clamp(0., 1.);
    let exposure_ev = -0.70 + 0.5 * twilight * twilight * (3. - 2. * twilight);
    CelestialFrame {
        hour,
        phase: if day { "Day" } else { "Night market" },
        true_sun_dir: sun,
        true_moon_dir: -sun,
        exposure_ev,
        wind_strength: 0.48,
    }
}

pub fn install(builder: &mut SceneBuilder) -> Result<SceneClock> {
    // A low layer of maritime haze lit by the actual local lamps.
    let atmo = &mut builder.render_config().atmosphere;
    atmo.fog_height_params = [0.0021, 0.0052, 1.8, 0.041];
    atmo.fog_extent = [54., 0.028, 420., 0.45];
    atmo.fog_albedo_and_aerial = [0.26, 0.42, 0.83, 0.49];
    atmo.mist_band_params = [22., 16., 16., 86.];
    atmo.mist_density_and_globals = [0.008, 0.018, 1., 0.27];
    atmo.horizon_haze = [241., 465., 224., 0.048];
    atmo.cloud_layer = [870., 290., 0.47, 1.65];
    atmo.cloud_wind = [5.8, -1.6, 5800., 0.95];

    // Activate Port Meridian's authored maritime volumetric haze, evening fireflies, and GPU PCG scatter
    // as scene defaults (explicit CLI flags override these after scene load).
    let opts = &mut builder.render_config().options;
    opts.clouds = engine_runtime::CloudMode::Scene;
    opts.fog = engine_runtime::FogMode::Scene;
    opts.particles = engine_runtime::ParticleMode::Fireflies;
    opts.pcg = engine_runtime::PcgMode::Scatter;
    let sun = builder.world().spawn(EntitySpawnDesc {
        name: "Celestial key".into(),
        tags: T::PERSISTENT | T::LIGHT | T::LIGHT_INFINITE,
        light: Some(
            LightComponent::directional([0.48, 0.65, 1.], 0.55, 0.32, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    builder.world_graph().add(
        SystemSpec::new("AfterlightSky")
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
            .reads(&["CelestialFrame"])
            .writes(&["SunTransform", "LightComponent"]),
        move |world, _, cmd| {
            let Some(cel) = world.resource::<CelestialFrame>() else {
                return;
            };
            let h = cel.true_sun_dir.y;
            let key = if h >= 0. {
                cel.true_sun_dir
            } else {
                cel.true_moon_dir
            };
            let color = if h >= 0. {
                [1., 0.74, 0.55]
            } else {
                [0.41, 0.62, 1.]
            };
            let power = if h >= 0. {
                2.7 * h.sqrt()
            } else {
                0.46 * (-h).sqrt()
            };
            cmd.transform(
                sun,
                DVec3::ZERO,
                LightComponent::aiming_rotation(-key),
                None,
            );
            cmd.insert(
                sun,
                LightComponent::directional(color, power, 0.42, 0.).with_casts_shadows(true),
            );
        },
    );
    Ok(SceneClock {
        hour: 20.65,
        cycle_seconds: 2400.,
        video_cycle_multiplier: 42.,
        audit_shots: &[
            ("market", 0., false),
            ("bar", 0.145, false),
            ("rooftops", 0.435, true),
            ("koi", 0.767, false),
            ("garden", 0.89, false),
        ],
        sky: sample,
    })
}
