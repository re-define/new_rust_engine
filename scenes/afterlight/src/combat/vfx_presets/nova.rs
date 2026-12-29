//! Act 3 (Arcane Nova Charge & Orbital Ground Slam) combat VFX presets.

use super::{burst_spawn, light_emitter};
use engine_sim::authoring::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, LightRendererSpec, ShapeLocation,
    SizeCurve4, SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset,
    VfxRenderer, VfxSystemAsset,
};
use glam::Vec3;

/// Skill 3A: Arcane Nova Charge — rotating ground magic rune circle + inward swirling vortex motes
/// pulled toward the hero's raised weapon via GPU `Vortex` + `PointAttractor`.
pub(in crate::combat) fn arcane_charge_aura() -> VfxSystemAsset {
    VfxSystemAsset::new("ArcaneChargeAura", 1.35)
        .with_emitter(ground_sigil())
        .with_emitter(charge_motes())
        .with_emitter(light_emitter(
            "ChargeLight",
            LightRendererSpec {
                color: [0.25, 0.75, 1.0],
                peak_intensity: 110.0,
                range: 12.0,
                radius: 0.45,
                intensity_curve: SizeCurve4 {
                    stops: [0.15, 0.55, 0.95, 1.0],
                },
                local_offset: Vec3::new(0.0, 1.5, 0.0),
            },
        ))
}

fn ground_sigil() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "GroundSigil".into(),
        local_offset: Vec3::new(0.0, 0.12, 0.0),
        spawn: burst_spawn(vec![(0.0, 1)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [1.85, 1.85],
        size_range: [5.6, 5.6],
        rotation_speed_range: [0.95, 0.95],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            drag: 0.0,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [4.5, 1.8, 12.0, 0.95],
                [2.5, 7.5, 16.0, 1.0],
                [11.0, 8.5, 2.2, 1.0],
                [12.0, 5.5, 1.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.30, 0.98, 1.08, 1.16],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::ArcaneSigil,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::GroundXZ,
            soft_fade_m: 0.03,
            emissive_boost: 1.35,
            uv_scroll_speed: 2.0,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn charge_motes() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "ChargeMotes".into(),
        local_offset: Vec3::new(0.0, 0.25, 0.0),
        spawn: EmitterSpawn {
            rate_per_sec: 160.0,
            bursts: vec![(0.0, 60)],
            per_meter: 0.0,
        },
        shape: ShapeLocation::Ring {
            radius: 2.8,
            thickness: 0.6,
        },
        velocity: InitialVelocity::Tangential {
            axis: Vec3::Y,
            speed_min: 1.8,
            speed_max: 3.4,
            upward_boost: 1.4,
        },
        lifetime_range: [0.65, 1.05],
        size_range: [0.09, 0.18],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            drag: 0.7,
            curl_strength: 1.8,
            curl_frequency: 1.5,
            curl_speed: 2.2,
            vortex_axis: Vec3::Y,
            vortex_strength: 5.5,
            vortex_pull_in: 2.2,
            attractor_offset: Vec3::new(0.0, 1.9, 0.0),
            attractor_strength: 16.0,
            attractor_radius: 0.25,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [1.2, 6.0, 16.0, 0.8],
                [4.0, 12.0, 22.0, 1.0],
                [14.0, 13.0, 6.0, 1.0],
                [18.0, 16.0, 12.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.3, 1.0, 0.8, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.12,
            velocity_stretch: 0.045,
            emissive_boost: 1.4,
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Skill 3B: Arcane Nova Ground Slam — triple expanding shockwave rings, vertical energy pillar,
/// 400+ bouncing golden/cyan sparks, expanding alpha-blended dust plume, and blinding HDR impact flash.
pub(in crate::combat) fn arcane_nova_slam(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("ArcaneNovaSlam", 2.2)
        .with_emitter(shockwaves())
        .with_emitter(sky_pillar())
        .with_emitter(impact_flare())
        .with_emitter(nova_sparks(ground_y))
        .with_emitter(slam_dust())
        .with_emitter(light_emitter(
            "NovaLight",
            LightRendererSpec {
                color: [0.55, 0.82, 1.0],
                peak_intensity: 320.0,
                range: 20.0,
                radius: 0.6,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.62, 0.18, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.4, 0.0),
            },
        ))
}

fn shockwaves() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "Shockwaves".into(),
        local_offset: Vec3::new(0.0, 0.12, 0.0),
        spawn: burst_spawn(vec![(0.0, 1), (0.08, 1), (0.18, 1)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [0.68, 0.82],
        size_range: [7.8, 9.5],
        rotation_speed_range: [0.6, 1.2],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [14.0, 9.5, 2.5, 1.0],
                [4.0, 8.5, 18.0, 0.95],
                [1.2, 4.0, 14.0, 0.50],
                [0.1, 0.6, 3.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.08, 0.65, 1.05, 1.32],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::ShockwaveRing,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::GroundXZ,
            soft_fade_m: 0.03,
            emissive_boost: 1.30,
            ring_inner_ratio: 0.80,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn sky_pillar() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "SkyPillar".into(),
        local_offset: Vec3::new(0.0, 3.4, 0.0),
        spawn: burst_spawn(vec![(0.0, 3)]),
        shape: ShapeLocation::Ring {
            radius: 0.25,
            thickness: 0.15,
        },
        velocity: InitialVelocity::Directional {
            dir: Vec3::Y,
            spread_deg: 4.0,
            speed_min: 1.5,
            speed_max: 3.5,
        },
        lifetime_range: [0.46, 0.64],
        size_range: [1.3, 1.85],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            drag: 1.2,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [10.0, 12.0, 20.0, 1.0],
                [2.5, 8.0, 18.0, 0.95],
                [1.2, 3.0, 12.0, 0.45],
                [0.0, 0.4, 2.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.55, 1.15, 0.80, 0.1],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SoftGlow,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::AxisY,
            soft_fade_m: 0.35,
            velocity_stretch: 3.4,
            emissive_boost: 1.20,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn impact_flare() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "ImpactFlare".into(),
        local_offset: Vec3::new(0.0, 0.6, 0.0),
        spawn: burst_spawn(vec![(0.0, 2)]),
        velocity: InitialVelocity::ZERO,
        lifetime_range: [0.28, 0.38],
        size_range: [3.2, 4.0],
        forces: ForceModules {
            gravity: Vec3::ZERO,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [14.0, 11.0, 5.0, 1.0],
                [4.5, 9.0, 18.0, 0.9],
                [1.2, 3.5, 10.0, 0.3],
                [0.0, 0.3, 1.5, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.3, 1.2, 0.75, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::StarFlare,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.20,
            emissive_boost: 1.30,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn nova_sparks(ground_y: f32) -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "NovaSparks".into(),
        local_offset: Vec3::new(0.0, 0.35, 0.0),
        spawn: burst_spawn(vec![(0.0, 420)]),
        shape: ShapeLocation::Ring {
            radius: 0.45,
            thickness: 0.25,
        },
        velocity: InitialVelocity::Cone {
            axis: Vec3::Y,
            angle_deg: 78.0,
            speed_min: 4.0,
            speed_max: 14.5,
        },
        lifetime_range: [0.75, 1.85],
        size_range: [0.07, 0.16],
        forces: ForceModules {
            gravity: Vec3::new(0.0, -10.5, 0.0),
            drag: 0.65,
            curl_strength: 4.5,
            curl_frequency: 1.6,
            curl_speed: 3.5,
            vortex_axis: Vec3::Y,
            vortex_strength: 3.2,
            ground_bounce_y: Some(ground_y + 0.03),
            bounce_restitution: 0.58,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [24.0, 20.0, 10.0, 1.0],
                [16.0, 9.5, 2.0, 1.0],
                [3.5, 8.5, 18.0, 0.85],
                [0.3, 1.5, 5.0, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [1.0, 0.95, 0.65, 0.0],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SparkNeedle,
            blend: SpriteBlend::Additive,
            alignment: SpriteAlign::VelocityAligned,
            soft_fade_m: 0.10,
            velocity_stretch: 0.058,
            emissive_boost: 1.5,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn slam_dust() -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: "SlamDust".into(),
        local_offset: Vec3::new(0.0, 0.35, 0.0),
        spawn: burst_spawn(vec![(0.02, 42)]),
        shape: ShapeLocation::Ring {
            radius: 0.9,
            thickness: 0.35,
        },
        velocity: InitialVelocity::Radial {
            speed_min: 3.2,
            speed_max: 6.2,
        },
        lifetime_range: [0.95, 1.75],
        size_range: [0.75, 1.45],
        rotation_speed_range: [-1.5, 1.5],
        forces: ForceModules {
            gravity: Vec3::new(0.0, 0.85, 0.0),
            drag: 2.1,
            curl_strength: 1.6,
            curl_frequency: 0.8,
            curl_speed: 1.2,
            ..Default::default()
        },
        color_over_life: ColorCurve4 {
            stops: [
                [0.55, 0.72, 0.95, 0.45],
                [0.24, 0.30, 0.40, 0.36],
                [0.14, 0.16, 0.22, 0.18],
                [0.08, 0.10, 0.14, 0.0],
            ],
        },
        size_over_life: SizeCurve4 {
            stops: [0.4, 0.95, 1.45, 1.85],
        },
        renderer: VfxRenderer::Sprite(SpriteRendererSpec {
            shape: SpriteShape::SmokePuff,
            blend: SpriteBlend::AlphaBlend,
            alignment: SpriteAlign::CameraFacing,
            soft_fade_m: 0.65,
            ..Default::default()
        }),
        ..Default::default()
    }
}
