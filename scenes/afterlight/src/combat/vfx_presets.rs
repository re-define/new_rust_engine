//! Reusable AAA combat skill VFX presets authored cleanly on `VfxSystemAsset` / `VfxEmitterAsset`.

use engine_sim::authoring::{
    ColorCurve4, EmitterSpawn, ForceModules, InitialVelocity, LightRendererSpec, ShapeLocation,
    SizeCurve4, SpriteAlign, SpriteBlend, SpriteRendererSpec, SpriteShape, VfxEmitterAsset,
    VfxRenderer, VfxSystemAsset,
};
use glam::Vec3;

/// Skill 1: Blazing Horizon Slash — fiery shockwave burst, ground-bouncing embers,
/// flying plasma crescent blade wave, and warm orange `LightRenderer` flash.
pub fn blazing_slash_impact(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("BlazingSlashImpact", 1.35)
        // 1. Flying Crescent Energy Slash Wave
        .with_emitter(VfxEmitterAsset {
            name: "CrescentWave".into(),
            local_offset: Vec3::new(0.0, 1.15, 0.6),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 3)],
                ..Default::default()
            },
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
        })
        // 2. Ground-bouncing fiery sparks with CurlNoise turbulence
        .with_emitter(VfxEmitterAsset {
            name: "FlameSparks".into(),
            local_offset: Vec3::new(0.0, 1.0, 0.5),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 180)],
                ..Default::default()
            },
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
        })
        // 3. Soft warm smoke/ember haze (AlphaBlend!)
        .with_emitter(VfxEmitterAsset {
            name: "AshSmoke".into(),
            local_offset: Vec3::new(0.0, 0.65, 0.5),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 26)],
                ..Default::default()
            },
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
        })
        // 4. Dynamic LightRenderer flash
        .with_emitter(VfxEmitterAsset {
            name: "SlashLight".into(),
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [1.0, 0.48, 0.12],
                peak_intensity: 140.0,
                range: 13.0,
                radius: 0.4,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.55, 0.12, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.2, 1.2),
            }),
            ..Default::default()
        })
}

/// Skill 2: Volt Dash-Blink — electric cyan burst, anamorphic star flare, swirling plasma sparks,
/// and bright electric-blue dynamic light strobe.
pub fn volt_dash_burst(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("VoltDashBurst", 1.1)
        // 1. Anamorphic impact star flare
        .with_emitter(VfxEmitterAsset {
            name: "VoltFlare".into(),
            local_offset: Vec3::new(0.0, 1.05, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 2)],
                ..Default::default()
            },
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
        })
        // 2. Electric shockwave ring on the ground
        .with_emitter(VfxEmitterAsset {
            name: "VoltGroundRing".into(),
            local_offset: Vec3::new(0.0, 0.11, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 2)],
                ..Default::default()
            },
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
        })
        // 3. Swirling electric sparks with vortex + ground bounce
        .with_emitter(VfxEmitterAsset {
            name: "VoltSparks".into(),
            local_offset: Vec3::new(0.0, 0.9, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 220)],
                ..Default::default()
            },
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
        })
        // 4. Electric blue LightRenderer flash
        .with_emitter(VfxEmitterAsset {
            name: "VoltLight".into(),
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [0.18, 0.72, 1.0],
                peak_intensity: 180.0,
                range: 15.0,
                radius: 0.35,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.42, 0.08, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.1, 0.0),
            }),
            ..Default::default()
        })
}

/// Skill 3A: Arcane Nova Charge — rotating ground magic rune circle + inward swirling vortex motes
/// pulled toward the hero's raised weapon via GPU `Vortex` + `PointAttractor`!
pub fn arcane_charge_aura() -> VfxSystemAsset {
    VfxSystemAsset::new("ArcaneChargeAura", 1.35)
        // 1. Rotating ground Arcane Sigil / Cyber-Rune Circle (raised above road crown!)
        .with_emitter(VfxEmitterAsset {
            name: "GroundSigil".into(),
            local_offset: Vec3::new(0.0, 0.12, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 1)],
                ..Default::default()
            },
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
        })
        // 2. Swirling energy motes pulled inward by GPU PointAttractor + Vortex!
        .with_emitter(VfxEmitterAsset {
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
        })
        // 3. Rising glowing channel light
        .with_emitter(VfxEmitterAsset {
            name: "ChargeLight".into(),
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [0.25, 0.75, 1.0],
                peak_intensity: 110.0,
                range: 12.0,
                radius: 0.45,
                intensity_curve: SizeCurve4 {
                    stops: [0.15, 0.55, 0.95, 1.0],
                },
                local_offset: Vec3::new(0.0, 1.5, 0.0),
            }),
            ..Default::default()
        })
}

/// Skill 3B: Arcane Nova Ground Slam — triple expanding shockwave rings, vertical energy pillar,
/// 400+ bouncing golden/cyan sparks, expanding alpha-blended dust plume, and blinding HDR impact flash!
pub fn arcane_nova_slam(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("ArcaneNovaSlam", 2.2)
        // 1. Triple staggered expanding ground Shockwave Rings
        .with_emitter(VfxEmitterAsset {
            name: "Shockwaves".into(),
            local_offset: Vec3::new(0.0, 0.12, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 1), (0.08, 1), (0.18, 1)],
                ..Default::default()
            },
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
        })
        // 2. Skyward vertical energy pillar (AxisY stretched glow!)
        .with_emitter(VfxEmitterAsset {
            name: "SkyPillar".into(),
            local_offset: Vec3::new(0.0, 3.4, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 3)],
                ..Default::default()
            },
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
        })
        // 3. Blinding core StarFlare
        .with_emitter(VfxEmitterAsset {
            name: "ImpactFlare".into(),
            local_offset: Vec3::new(0.0, 0.6, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 2)],
                ..Default::default()
            },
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
        })
        // 4. 420+ Bouncing golden-cyan explosion sparks with CurlNoise & Vortex
        .with_emitter(VfxEmitterAsset {
            name: "NovaSparks".into(),
            local_offset: Vec3::new(0.0, 0.35, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 420)],
                ..Default::default()
            },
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
        })
        // 5. Outward rolling volumetric shockwave dust/smoke ring (AlphaBlend)
        .with_emitter(VfxEmitterAsset {
            name: "SlamDust".into(),
            local_offset: Vec3::new(0.0, 0.35, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.02, 42)],
                ..Default::default()
            },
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
        })
        // 6. Blazing Nova LightRenderer flash
        .with_emitter(VfxEmitterAsset {
            name: "NovaLight".into(),
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [0.55, 0.82, 1.0],
                peak_intensity: 320.0,
                range: 20.0,
                radius: 0.6,
                intensity_curve: SizeCurve4 {
                    stops: [1.0, 0.62, 0.18, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.4, 0.0),
            }),
            ..Default::default()
        })
}

/// Skill 4: Twin-Spiral Ultimate Finisher — persistent swirling fire & cyan-plasma embers
/// vortexing skyward around the warrior!
pub fn twin_spiral_vortex(ground_y: f32) -> VfxSystemAsset {
    VfxSystemAsset::new("TwinSpiralVortex", 2.4)
        // 1. Rising golden-crimson fire embers in a strong GPU Vortex
        .with_emitter(VfxEmitterAsset {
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
        })
        // 2. Counter-rotating cyan-magenta plasma sparks
        .with_emitter(VfxEmitterAsset {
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
        })
        // 3. Expanding ground rune ring during spiral
        .with_emitter(VfxEmitterAsset {
            name: "SpiralSigil".into(),
            local_offset: Vec3::new(0.0, 0.12, 0.0),
            spawn: EmitterSpawn {
                bursts: vec![(0.0, 1), (0.85, 1)],
                ..Default::default()
            },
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
        })
        // 4. Warm-gold swirling light
        .with_emitter(VfxEmitterAsset {
            name: "SpiralLight".into(),
            renderer: VfxRenderer::Light(LightRendererSpec {
                color: [1.0, 0.58, 0.28],
                peak_intensity: 200.0,
                range: 16.0,
                radius: 0.5,
                intensity_curve: SizeCurve4 {
                    stops: [0.85, 1.0, 0.65, 0.0],
                },
                local_offset: Vec3::new(0.0, 1.3, 0.0),
            }),
            ..Default::default()
        })
}
