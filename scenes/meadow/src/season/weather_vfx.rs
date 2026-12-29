//! Niagara seasonal weather VFX presets (Summer pollen, Autumn leaves, Winter snowfall & step puffs).

use engine_sim::authoring::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, ShapeLocation, SizeCurve4,
    SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset, VfxRenderer,
    VfxSystemAsset,
};
use glam::Vec3;

pub fn summer_pollen_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowSummerPollen", 1.2).with_emitter(VfxEmitterAsset {
        name: "SunlitPollen".into(),
        local_offset: Vec3::new(0.0, 2.2, 0.0),
        spawn: EmitterSpawn {
            bursts: vec![(0.0, 14)],
            ..Default::default()
        },
        shape: ShapeLocation::Box {
            half_extents: Vec3::new(9.5, 2.2, 8.0),
        },
        velocity: InitialVelocity::Directional {
            dir: Vec3::new(0.85, 0.15, 0.2),
            spread_deg: 28.0,
            speed_min: 0.45,
            speed_max: 1.15,
        },
        lifetime_range: [2.2, 3.8],
        size_range: [0.05, 0.10],
        forces: ForceModules {
            gravity: Vec3::new(0.0, 0.05, 0.0),
            drag: 0.35,
            curl_strength: 0.85,
            curl_frequency: 0.45,
            curl_speed: 0.8,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [1.6, 1.9, 1.1, 0.0],
                [1.8, 2.1, 1.2, 0.75],
                [1.4, 1.8, 1.0, 0.55],
                [1.0, 1.4, 0.8, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.3, 1.0, 0.9, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SoftGlow,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.25,
            emissive_boost: 0.9,
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn autumn_leaves_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowAutumnLeaves", 1.0).with_emitter(VfxEmitterAsset {
        name: "DriftingAutumnLeaves".into(),
        local_offset: Vec3::new(-3.2, 4.8, -0.5),
        spawn: EmitterSpawn {
            bursts: vec![(0.0, 26)],
            ..Default::default()
        },
        shape: ShapeLocation::Box {
            half_extents: Vec3::new(8.5, 2.8, 6.5),
        },
        velocity: InitialVelocity::Directional {
            dir: Vec3::new(0.90, -0.34, 0.32),
            spread_deg: 32.0,
            speed_min: 1.4,
            speed_max: 3.6,
        },
        lifetime_range: [2.0, 3.6],
        size_range: [0.11, 0.20],
        rotation_speed_range: [-4.5, 4.5],
        forces: ForceModules {
            gravity: Vec3::new(0.65, -0.95, 0.18),
            drag: 0.55,
            curl_strength: 2.2,
            curl_frequency: 0.65,
            curl_speed: 1.4,
            ground_bounce_y: Some(0.15),
            bounce_restitution: 0.22,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [1.65, 0.52, 0.08, 0.0],
                [1.85, 0.60, 0.10, 0.96],
                [1.45, 0.32, 0.06, 0.90],
                [0.95, 0.18, 0.04, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.6, 1.05, 0.95, 0.3],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::AlphaBlend,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.15,
            velocity_stretch: 0.025,
            emissive_boost: 1.0,
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn winter_snowfall_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowWinterSnow", 1.0).with_emitter(VfxEmitterAsset {
        name: "SnowFlurries".into(),
        local_offset: Vec3::new(0.0, 5.8, 1.0),
        spawn: EmitterSpawn {
            bursts: vec![(0.0, 48)],
            ..Default::default()
        },
        shape: ShapeLocation::Box {
            half_extents: Vec3::new(12.0, 2.6, 10.5),
        },
        velocity: InitialVelocity::Directional {
            dir: Vec3::new(0.45, -0.88, 0.12),
            spread_deg: 24.0,
            speed_min: 1.2,
            speed_max: 2.6,
        },
        lifetime_range: [2.4, 4.2],
        size_range: [0.08, 0.18],
        forces: ForceModules {
            gravity: Vec3::new(0.35, -0.55, 0.05),
            drag: 0.45,
            curl_strength: 1.5,
            curl_frequency: 0.55,
            curl_speed: 1.1,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [1.8, 2.0, 2.4, 0.0],
                [2.2, 2.4, 2.8, 0.95],
                [1.8, 2.1, 2.6, 0.80],
                [1.2, 1.5, 2.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.5, 1.0, 0.95, 0.2],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SoftGlow,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.20,
            emissive_boost: 0.92,
            ..Default::default()
        }),
        ..Default::default()
    })
}

pub fn winter_footstep_puff_vfx() -> VfxSystemAsset {
    VfxSystemAsset::new("MeadowSnowStepPuff", 0.75).with_emitter(VfxEmitterAsset {
        name: "BootSnowSpray".into(),
        local_offset: Vec3::new(0.0, 0.14, 0.0),
        spawn: EmitterSpawn {
            bursts: vec![(0.0, 14)],
            ..Default::default()
        },
        shape: ShapeLocation::Ring {
            radius: 0.18,
            thickness: 0.08,
        },
        velocity: InitialVelocity::Cone {
            axis: Vec3::Y,
            angle_deg: 68.0,
            speed_min: 0.7,
            speed_max: 2.1,
        },
        lifetime_range: [0.35, 0.70],
        size_range: [0.16, 0.34],
        forces: ForceModules {
            gravity: Vec3::new(0.0, -3.5, 0.0),
            drag: 2.2,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [0.92, 0.96, 1.0, 0.52],
                [0.82, 0.90, 1.0, 0.35],
                [0.72, 0.84, 0.98, 0.14],
                [0.68, 0.80, 0.96, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.45, 1.05, 1.35, 1.5],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SmokePuff,
            blend: SpriteBlend::AlphaBlend,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.25,
            ..Default::default()
        }),
        ..Default::default()
    })
}
