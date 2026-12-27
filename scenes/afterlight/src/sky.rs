//! Blue hour into night. The moon and sun share one VSM directional caster.
use anyhow::Result;
use engine_core::EntityTags as T;
use engine_sim::{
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
    // Coastal horizon haze, physical aerial perspective, and advected cloud deck.
    let atmo = &mut builder.render_config().atmosphere;
    atmo.aerial_and_airglow = [0.26, 0.42, 0.83, 0.49];
    atmo.atmosphere_globals = [0.018, 0.0, 0.0, 0.0];
    atmo.horizon_haze = [241., 465., 224., 0.048];
    atmo.cloud_layer = [870., 290., 0.47, 1.65];
    atmo.cloud_wind = [5.8, -1.6, 5800., 0.95];

    // Activate Port Meridian's authored clouds, evening fireflies, and GPU PCG scatter
    // as scene defaults (explicit CLI flags override these after scene load).
    let opts = &mut builder.render_config().options;
    opts.clouds = engine_sim::CloudMode::Scene;
    opts.particles = engine_sim::ParticleMode::Fireflies;
    opts.pcg = engine_sim::PcgMode::Scatter;
    let sun = builder.world().spawn(EntitySpawnDesc {
        name: "Celestial key".into(),
        tags: T::PERSISTENT | T::LIGHT,
        light: Some(
            LightComponent::directional([0.48, 0.65, 1.], 0.55, 0.32, 0.).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;
    use engine_sim::{GraphProduct, GraphSystem, wprod, wsys};
    let mut last_sun_state: Option<([u32; 3], u32)> = None;
    builder.world_graph().add(
        SystemSpec::new("AfterlightSky")
            .after(&[wsys::StreamingCommit::NAME])
            .before(&[wsys::PreSimulation::NAME])
            .reads(&[wprod::CelestialFrame::NAME])
            .writes(&["SunTransform", wprod::LightComponent::NAME]),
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
                let horizon = (h / 0.08).clamp(0., 1.);
                let fade = horizon * horizon * (3. - 2. * horizon);
                2.7 * h.max(0.08).sqrt() * fade
            } else {
                let horizon = (-h / 0.08).clamp(0., 1.);
                let fade = horizon * horizon * (3. - 2. * horizon);
                0.46 * (-h).max(0.08).sqrt() * fade
            };
            let state_bits = (
                [key.x.to_bits(), key.y.to_bits(), key.z.to_bits()],
                power.to_bits(),
            );
            if last_sun_state == Some(state_bits) {
                return;
            }
            last_sun_state = Some(state_bits);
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
