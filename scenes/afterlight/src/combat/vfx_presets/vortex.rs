//! Act 4 (Twin-Spiral Ultimate Finisher) combat vortex VFX preset.

use super::{burst_spawn, light_emitter};
use engine_sim::authoring::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, LightRendererSpec, ShapeLocation,
    SizeCurve4, SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset,
    VfxRenderer, VfxSystemAsset,
};
use glam::Vec3;

/// Skill 4: Twin-Spiral Ultimate Finisher — persistent swirling fire & cyan-plasma embers
/// vortexing skyward around the warrior.
pub(in crate::combat) fn twin_spiral_vortex(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("TwinSpiralVortex", 2.4)
        .with_emitter(fire_spiral(ground_y))
        .with_emitter(plasma_spiral())
        .with_emitter(spiral_sigil())
        .with_emitter(light_emitter(
            "SpiralLight",
            LightRendererSpec {
                color: [1.0, 0.58, 0.28],
                peak_intensity: 200.0,
                range: 16.0,
                radius: 0.5,
                intensity_curve: SizeCurve4 {
                    stops: [0.85, 1.0, 0.65, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.3, 0.0),
            },
        ))
}

fn fire_spiral(ground_y: f32) -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "FireSpiral".into(),
        local_offset: Vec3::new(0.0, 0.35, 0.0),
        spawn: EmitterSpawn {
            rate_per_sec: 220.0,
            bursts: vec![(0.0, 120)],
            per_meter: 0.0,
        },
        shape: ShapeLocation::Ring {
            radius: 1.5,
            thickness: 0.35,
        },
        velocity: InitialVelocity::Tangential {
            axis: Vec3::Y,
            speed_min: 4.5,
            speed_max: 7.5,
            upward_boost: 3.2,
        },
        lifetime_range: [0.7, 1.4],
        size_range: [0.08, 0.17],
        forces: ForceModules {
            gravity: Vec3::new(0.0, 1.5, 0.0),
            drag: 0.55,
            curl_strength: 3.2,
            curl_frequency: 1.6,
            curl_speed: 3.0,
            vortex_axis: Vec3::Y,
            vortex_strength: 9.0,
            vortex_pull_in: 1.4,
            ground_bounce_y: Some(ground_y + 0.03),
            bounce_restitution: 0.45,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [20.0, 15.0, 5.0, 1.0],
                [16.0, 4.8, 0.5, 1.0],
                [8.0, 1.0, 0.25, 0.8],
                [1.5, 0.1, 0.05, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.7, 1.1, 0.75, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.10,
            velocity_stretch: 0.05,
            emissive_boost: 1.5,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn plasma_spiral() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "PlasmaSpiral".into(),
        local_offset: Vec3::new(0.0, 0.55, 0.0),
        spawn: EmitterSpawn {
            rate_per_sec: 180.0,
            bursts: vec![(0.0, 90)],
            per_meter: 0.0,
        },
        shape: ShapeLocation::Ring {
            radius: 2.0,
            thickness: 0.4,
        },
        velocity: InitialVelocity::Tangential {
            axis: -Vec3::Y,
            speed_min: 4.0,
            speed_max: 6.5,
            upward_boost: 2.6,
        },
        lifetime_range: [0.65, 1.3],
        size_range: [0.09, 0.18],
        forces: ForceModules {
            gravity: Vec3::new(0.0, 0.8, 0.0),
            drag: 0.5,
            curl_strength: 3.5,
            curl_frequency: 1.8,
            curl_speed: 3.2,
            vortex_axis: -Vec3::Y,
            vortex_strength: 8.0,
            vortex_pull_in: 1.2,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [8.0, 20.0, 26.0, 1.0],
                [2.5, 11.0, 24.0, 1.0],
                [6.0, 2.5, 18.0, 0.8],
                [1.0, 0.2, 4.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.6, 1.15, 0.75, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SoftGlow,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.15,
            emissive_boost: 1.4,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn spiral_sigil() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "SpiralSigil".into(),
        local_offset: Vec3::new(0.0, 0.12, 0.0),
        spawn: burst_spawn(vec![(0.0, 1), (0.85, 1)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [1.1, 1.25],
        size_range: [6.2, 7.0],
        rotation_speed_range: [-1.4, -1.4],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [12.0, 4.0, 0.6, 0.95],
                [8.5, 2.4, 13.0, 1.0],
                [1.2, 6.5, 16.0, 0.65],
                [0.1, 0.8, 2.5, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.2, 0.95, 1.15, 1.3],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::ArcaneSigil,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::GroundXZ,
            soft_fade_m: 0.03,
            emissive_boost: 1.35,
            uv_scroll_speed: 2.2,
            ..Default::default()
        }),
        ..Default::default()
    }
}
