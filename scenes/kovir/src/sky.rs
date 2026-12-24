//! Northern Kovir golden-hour fjord sky, alpine clouds, and snow surface parameters.
use anyhow::Result;
use engine_assets::GpuWorldSurfaceParams;
use engine_core::EntityTags as T;
use engine_runtime::{
    SystemSpec,
    scene::{CelestialFrame, SceneBuilder, SceneClock},
};
use engine_world::{EntitySpawnDesc, LightComponent};
use glam::{DVec3, Vec3};

fn sample(hour: f32) -> CelestialFrame {
    // High-latitude Kovir solar arc: at hour ~15.4 the sun shines warmly from the
    // south-southwest fjord opening (~27 deg elevation), flooding the pine valley,
    // Valdrest harbor market, and snow-capped mountain flanks with crisp golden sunlight!
    let (s, c) = ((hour - 6.0) * std::f32::consts::TAU / 24.0).sin_cos();
    let sun = Vec3::new(-c * 0.72 + 0.16, s * 0.68, 0.56 - c * 0.22).normalize();
    let day = sun.y > 0.04;
    let twilight = (sun.y * 2.8 + 0.25).clamp(0.0, 1.0);
    let exposure_ev = -0.35 + 0.55 * twilight * twilight * (3.0 - 2.0 * twilight);
    CelestialFrame {
        hour,
        phase: if day {
            "Kovir Golden Afternoon"
        } else {
            "Valdrest Hearth Night"
        },
        true_sun_dir: sun,
        true_moon_dir: Vec3::new(-sun.x, (-sun.y).max(0.32), 0.52).normalize(),
        exposure_ev,
        wind_strength: 0.76,
    }
}

fn key_light(cel: &CelestialFrame) -> (Vec3, [f32; 3], f32) {
    let h = cel.true_sun_dir.y;
    let day = h >= 0.0;
    let key = if day {
        cel.true_sun_dir
    } else {
        cel.true_moon_dir
    };
    // Crisp golden-amber Nordic afternoon sun vs cool moonlight, smoothly
    // tapering through 0 across the horizon so dusk/dawn never produces a
    // single-frame brightness cliff.
    let warmth = (1.0 - (h * 1.9).clamp(0.0, 1.0)).powf(1.2);
    let color = if day {
        [1.0, 0.90 - 0.16 * warmth, 0.78 - 0.28 * warmth]
    } else {
        [0.44, 0.64, 0.98]
    };
    let power = if day {
        let horizon = (h / 0.16).clamp(0.0, 1.0);
        let fade = horizon * horizon * (3.0 - 2.0 * horizon);
        6.8 * h.max(0.08).sqrt() * fade
    } else {
        let horizon = (-h / 0.12).clamp(0.0, 1.0);
        let fade = horizon * horizon * (3.0 - 2.0 * horizon);
        0.56 * key.y.max(0.1).sqrt() * fade
    };
    (key, color, power)
}

pub fn install(builder: &mut SceneBuilder) -> Result<SceneClock> {
    // Configure 4-layer triplanar Kovir mountain terrain + altitude snow coat + subtle harbor dampness.
    builder.render_config().world_surface = GpuWorldSurfaceParams {
        triplanar_scales: [0.055, 0.085, 0.065, 0.048],
        // Snow starts dusting slopes above 18 m and forms dense alpine snowfields above 34 m
        coat_altitude: [18.0, 36.0, 0.92, 1.15],
        coat_tint_rough: [0.92, 0.95, 1.0, 0.38],
        // Steep rocky fjord cliffs show stratified dark Kovir basalt
        strata_tint_strength: [0.68, 0.72, 0.78, 0.82],
        strata_mask_params: [1.5, 10.0, 0.36, 0.72],
        // Valley floor & low slopes carry lush mossy pine-needle loam up to 24 m
        ground_mask_params: [18.0, 32.0, 0.62, 0.86],
        ground_tint_prop_alt: [0.88, 0.96, 0.82, 4.0],
        // Subtle coastal wetness (0.18) gives damp glint to Valdrest cobblestones
        weather_and_globals: [0.18, 28.0, 0.0, 1.0 / 60.0],
    };

    // Crisp Nordic fjord air, physical aerial perspective, and alpine cloud layer.
    let atmo = &mut builder.render_config().atmosphere;
    atmo.aerial_and_airglow = [0.58, 0.70, 0.86, 0.62];
    atmo.atmosphere_globals = [0.022, 0.0, 0.0, 0.0];
    atmo.horizon_haze = [220.0, 480.0, 260.0, 0.055];
    atmo.cloud_layer = [920.0, 340.0, 0.54, 1.45];
    atmo.cloud_wind = [7.5, -2.4, 5400.0, 0.92];

    // Activate Kovir's authored alpine clouds, snow flurries, and GPU PCG scatter
    // as scene defaults (explicit CLI flags still override these cleanly after scene load).
    let opts = &mut builder.render_config().options;
    opts.clouds = engine_runtime::CloudMode::Scene;
    opts.particles = engine_runtime::ParticleMode::Snow;
    opts.pcg = engine_runtime::PcgMode::Scatter;

    let sun = builder.world().spawn(EntitySpawnDesc {
        name: "Kovir Sun".into(),
        tags: T::PERSISTENT | T::LIGHT | T::LIGHT_INFINITE,
        light: Some(
            LightComponent::directional([1.0, 0.78, 0.54], 3.2, 0.52, 0.0).with_casts_shadows(true),
        ),
        ..Default::default()
    })?;

    builder.world_graph().add(
        SystemSpec::new("KovirSky")
            .after(&["StreamingCommit"])
            .before(&["PreSimulation"])
            .reads(&[<engine_runtime::wprod::CelestialFrame as engine_runtime::GraphProduct>::NAME])
            .writes(&[
                "SunTransform",
                <engine_runtime::wprod::LightComponent as engine_runtime::GraphProduct>::NAME,
            ]),
        move |world, _, cmd| {
            let Some(cel) = world.resource::<CelestialFrame>() else {
                return;
            };
            let (key, color, power) = key_light(cel);
            cmd.transform(
                sun,
                DVec3::ZERO,
                LightComponent::aiming_rotation(-key),
                None,
            );
            cmd.insert(
                sun,
                LightComponent::directional(color, power, 0.58, 0.0).with_casts_shadows(true),
            );
        },
    );

    Ok(SceneClock {
        hour: 15.25,
        cycle_seconds: 2400.0,
        video_cycle_multiplier: 36.0,
        audit_shots: &[
            ("forest_ride", 0.02, false),
            ("bridge_approach", 0.25, false),
            ("market_forge", 0.50, false),
            ("harbor_pier", 0.76, false),
            ("fjord_overview", 0.91, true),
        ],
        sky: sample,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dusk_and_dawn_key_light_power_is_continuous_across_horizon() {
        let steps = 2400; // 0.01h (36s) resolution across full 24h cycle
        let mut prev = key_light(&sample(0.0)).2;
        for i in 1..=steps {
            let hour = 24.0 * (i as f32) / (steps as f32);
            let cur = key_light(&sample(hour)).2;
            assert!(
                (cur - prev).abs() < 0.08,
                "brightness jump at hour={hour:.3}: {prev:.4} -> {cur:.4}"
            );
            prev = cur;
        }
        // Afternoon default (15.25h) stays bright and unaffected by the horizon taper.
        assert!(key_light(&sample(15.25)).2 > 4.0);
    }
}
