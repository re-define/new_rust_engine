//! Act 1 (Blazing Horizon Slash) & Act 2 (Volt Dash-Blink) combat strike VFX presets.

use super::{burst_spawn, light_emitter};
use engine_sim::authoring::{
    ColorCurve4, ForceModules, InitialVelocity, LightRendererSpec, ShapeLocation, SizeCurve4,
    SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset, VfxRenderer,
    VfxSystemAsset,
};
use glam::Vec3;

/// Skill 1: Blazing Horizon Slash — fiery shockwave burst, ground-bouncing embers,
/// flying plasma crescent blade wave, and warm orange `LightRenderer` flash.
pub(in crate::combat) fn blazing_slash_impact(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("BlazingSlashImpact", 1.35)
        .with_emitter(crescent_wave())
        .with_emitter(flame_sparks(ground_y))
        .with_emitter(ash_smoke())
        .with_emitter(light_emitter(
            "SlashLight",
            LightRendererSpec {
                color: [1.0, 0.48, 0.12],
                peak_intensity: 140.0,
                range: 13.0,
                radius: 0.4,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.55, 0.12, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.2, 1.2),
            },
        ))
}

fn crescent_wave() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "CrescentWave".into(),
        local_offset: Vec3::new(0.0, 1.15, 0.6),
        spawn: burst_spawn(vec![(0.0, 3)]),
        shape: ShapeLocation::Point,
        velocity: InitialVelocity::Directional {
            dir: Vec3::Z,
            spread_deg: 4.0,
            speed_min: 7.5,
            speed_max: 9.2,
        },
        lifetime_range: [0.46, 0.62],
        size_range: [2.8, 3.4],
        rotation_speed_range: [0.0, 0.0],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            drag: 1.3,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [14.0, 5.5, 0.6, 1.0],
                [11.5, 2.4, 0.15, 1.0],
                [6.0, 0.65, 0.06, 0.75],
                [1.2, 0.08, 0.01, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.55, 1.08, 1.32, 0.90],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SlashCrescent,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::EmitterOriented,
            soft_fade_m: 0.15,
            velocity_stretch: 0.0,
            emissive_boost: 1.35,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn flame_sparks(ground_y: f32) -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "FlameSparks".into(),
        local_offset: Vec3::new(0.0, 1.0, 0.5),
        spawn: burst_spawn(vec![(0.0, 180)]),
        shape: ShapeLocation::Sphere {
            radius: 0.45,
            surface_only: false,
        },
        velocity: InitialVelocity::Cone {
            axis: Vec3::new(0.0, 0.35, 1.0),
            angle_deg: 55.0,
            speed_min: 3.5,
            speed_max: 11.5,
        },
        lifetime_range: [0.55, 1.25],
        size_range: [0.07, 0.15],
        forces: ForceModules {
            gravity: Vec3::new(0.0, -9.5, 0.0),
            drag: 0.8,
            curl_strength: 3.5,
            curl_frequency: 1.8,
            curl_speed: 3.0,
            ground_bounce_y: Some(ground_y + 0.03),
            bounce_restitution: 0.52,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [14.0, 7.5, 1.2, 1.0],
                [11.0, 2.8, 0.18, 1.0],
                [5.5, 0.65, 0.05, 0.8],
                [0.8, 0.08, 0.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.9, 1.0, 0.65, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.10,
            velocity_stretch: 0.055,
            emissive_boost: 1.4,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn ash_smoke() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "AshSmoke".into(),
        local_offset: Vec3::new(0.0, 0.65, 0.5),
        spawn: burst_spawn(vec![(0.0, 26)]),
        shape: ShapeLocation::Ring {
            radius: 0.7,
            thickness: 0.3,
        },
        velocity: InitialVelocity::Cone {
            axis: Vec3::new(0.0, 0.5, 0.8),
            angle_deg: 65.0,
            speed_min: 0.8,
            speed_max: 2.6,
        },
        lifetime_range: [0.65, 1.2],
        size_range: [0.55, 1.15],
        rotation_speed_range: [-1.4, 1.4],
        forces: ForceModules {
            gravity: Vec3::new(0.0, 0.9, 0.0),
            drag: 1.8,
            curl_strength: 1.2,
            curl_frequency: 0.9,
            curl_speed: 1.0,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [0.95, 0.42, 0.18, 0.42],
                [0.32, 0.20, 0.16, 0.34],
                [0.14, 0.13, 0.15, 0.18],
                [0.08, 0.08, 0.10, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.45, 0.95, 1.35, 1.65],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SmokePuff,
            blend: SpriteBlend::AlphaBlend,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.55,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Skill 2: Volt Dash-Blink — electric cyan burst, anamorphic star flare, swirling plasma sparks,
/// and bright electric-blue dynamic light strobe.
pub(in crate::combat) fn volt_dash_burst(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("VoltDashBurst", 1.1)
        .with_emitter(volt_flare())
        .with_emitter(volt_ground_ring())
        .with_emitter(volt_sparks(ground_y))
        .with_emitter(light_emitter(
            "VoltLight",
            LightRendererSpec {
                color: [0.18, 0.72, 1.0],
                peak_intensity: 180.0,
                range: 15.0,
                radius: 0.35,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.42, 0.08, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.1, 0.0),
            },
        ))
}

fn volt_flare() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "VoltFlare".into(),
        local_offset: Vec3::new(0.0, 1.05, 0.0),
        spawn: burst_spawn(vec![(0.0, 2)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [0.22, 0.32],
        size_range: [2.2, 3.0],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            drag: 0.0,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [4.5, 12.0, 22.0, 1.0],
                [1.0, 6.5, 18.0, 0.9],
                [0.2, 2.2, 9.5, 0.35],
                [0.0, 0.3, 1.5, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.35, 1.15, 0.78, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::StarFlare,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.15,
            emissive_boost: 1.25,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn volt_ground_ring() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "VoltGroundRing".into(),
        local_offset: Vec3::new(0.0, 0.11, 0.0),
        spawn: burst_spawn(vec![(0.0, 2)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [0.40, 0.55],
        size_range: [3.2, 4.2],
        rotation_speed_range: [1.5, 2.5],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [2.5, 10.0, 20.0, 1.0],
                [0.8, 5.8, 16.0, 0.9],
                [0.2, 2.2, 9.5, 0.45],
                [0.0, 0.3, 2.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.12, 0.72, 1.15, 1.45],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::ShockwaveRing,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::GroundXZ,
            soft_fade_m: 0.03,
            emissive_boost: 1.25,
            ring_inner_ratio: 0.78,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn volt_sparks(ground_y: f32) -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "VoltSparks".into(),
        local_offset: Vec3::new(0.0, 0.9, 0.0),
        spawn: burst_spawn(vec![(0.0, 220)]),
        shape: ShapeLocation::Sphere {
            radius: 0.65,
            surface_only: true,
        },
        velocity: InitialVelocity::Radial {
            speed_min: 3.0,
            speed_max: 11.0,
        },
        lifetime_range: [0.35, 0.95],
        size_range: [0.06, 0.14],
        forces: ForceModules {
            gravity: Vec3::new(0.0, -7.5, 0.0),
            drag: 1.1,
            curl_strength: 6.0,
            curl_frequency: 2.4,
            curl_speed: 5.5,
            vortex_axis: Vec3::Y,
            vortex_strength: 4.5,
            vortex_pull_in: 0.4,
            ground_bounce_y: Some(ground_y + 0.03),
            bounce_restitution: 0.6,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [5.5, 14.0, 24.0, 1.0],
                [1.2, 7.5, 20.0, 1.0],
                [1.8, 2.2, 14.0, 0.75],
                [0.2, 0.4, 3.5, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [1.0, 0.95, 0.6, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.08,
            velocity_stretch: 0.06,
            emissive_boost: 1.5,
            ..Default::default()
        }),
        ..Default::default()
    }
}
