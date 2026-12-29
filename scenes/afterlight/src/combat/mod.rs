//! Hero Combat Animation & UE6 Niagara Skill VFX Showcase (`--scene combat`).
//!
//! Demonstrates:
//! - Procedural 30-fps 15-bone keyframe combat animations appended directly into a real UAF `MotionBank`
//!   (evaluated by `UafInstance` + `InertializationTrait` + `FullBodyRig` + `BoneSocketAttachment`).
//! - Procedural glowing Plasma Greatswords attached to `hand_r` via `BoneSocketAttachment`.
//! - UE6 Niagara `VfxWorld` + `VfxDataChannel` driving 4 distinct multi-emitter combat skills:
//!   1. Blazing Horizon Slash (Fire blade ribbon + flying crescent wave + bouncing sparks + orange light)
//!   2. Volt Dash-Blink & Lightning Chain (Mover dash + cyan ribbon + crackling multi-branch lightning)
//!   3. Arcane Nova Charge & Orbital Ground Slam (Rotating 5.4m ground sigil + Vortex/Attractor motes +
//!      airborne leap slam + triple shockwaves + vertical pillar + 420 bouncing sparks + volumetric dust)
//!   4. Twin-Spiral Ultimate Finisher (360° dual-helix fire + plasma ribbons + rising GPU vortex spiral).

use super::{Inventory, library};
use anyhow::{Context, Result};
use engine_sim::authoring::{
    AssetHandle, AssetId, BodyKind, BoneSocketAttachment, ColliderShape, DrawDistance, EntityId,
    EntitySpawnDesc, EntityTags as T, MaterialAsset, MotionBank, MoverComponent, MoverInputCmd,
    Phase, PhysicsBodySpawn, ShadingModel, SkinComponent, TraitStack, UafInstance,
    VfxAttachedRibbon, VfxBurstEvent, VfxLightningEvent, VfxRibbonStyle, VfxSystemId, VfxWorld,
    World,
};
use engine_sim::{
    AgentBehavior, AgentMotion, AgentPart, AgentUpdate, NpcAgent, scene::SceneBuilder,
};
use glam::{DVec3, Quat, Vec3};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

/// Arena center on Port Meridian's rain-slicked asphalt avenue directly in front of `东岸商会 SAFFRON`.
pub(super) const ARENA_CENTER: DVec3 = DVec3::new(0.5, 0.0, -70.0);
const HERO_START: DVec3 = DVec3::new(0.5, 0.0, -71.8);
const RIVAL_START: DVec3 = DVec3::new(0.5, 0.0, -67.8);
const CYCLE_SECONDS: f64 = 12.0;

// =============================================================================
// 1. Procedural Glowing Cyber-Katana / Plasma Greatsword Meshes
mod clips;
mod vfx_presets;
use clips::{append_combat_clips, build_sword_blade_mesh, build_sword_hilt_mesh};
use vfx_presets as presets;

#[derive(Default)]
struct SharedClock {
    start_s: OnceLock<f64>,
}

impl SharedClock {
    fn cycle_time(&self, game_s: f64) -> (f64, u32) {
        let t0 = *self.start_s.get_or_init(|| game_s);
        let elapsed = (game_s - t0).max(0.0);
        let cycle = (elapsed / CYCLE_SECONDS).floor() as u32;
        (elapsed % CYCLE_SECONDS, cycle)
    }
}

struct CombatHeroBehavior {
    clock: Arc<SharedClock>,
    home: DVec3,
    rival_pos: DVec3,
}

impl AgentBehavior for CombatHeroBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let (t, _) = self.clock.cycle_time(agent.time.game_end_s);
        let pos = agent.mover.state.position;
        let to_rival = (self.rival_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let face_dir = to_rival.normalize_or(Vec3::Z);

        // Compute desired clip & arena movement across the 4 choreographed combat acts!
        let (clip, desired_pos, speed) = if t < 0.45 {
            ("combat_stance", self.home, 2.5)
        } else if t < 2.25 {
            // Act 1: Blazing Horizon Slash (step forward slightly on slash)
            let target = if t > 0.85 {
                self.home + DVec3::new(0.0, 0.0, 0.55)
            } else {
                self.home
            };
            ("combat_slash", target, 2.8)
        } else if t < 2.80 {
            ("combat_stance", self.home + DVec3::new(0.0, 0.0, 0.35), 2.5)
        } else if t < 4.75 {
            // Act 2: Volt Dash-Blink forward!
            let target = if t >= 3.45 {
                self.home + DVec3::new(0.0, 0.0, 2.25)
            } else {
                self.home
            };
            ("combat_dash", target, 6.8)
        } else if t < 5.60 {
            // Reposition cleanly to center for Arcane Nova!
            (
                "combat_stance",
                ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4),
                3.6,
            )
        } else if t < 7.05 {
            // Act 3A: Arcane Nova Charge
            (
                "combat_charge",
                ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4),
                2.5,
            )
        } else if t < 8.65 {
            // Act 3B: Airborne Leap & Ground Slam forward!
            let target = if t >= 7.25 {
                ARENA_CENTER + DVec3::new(0.0, 0.0, 0.35)
            } else {
                ARENA_CENTER + DVec3::new(0.0, 0.0, -0.4)
            };
            ("combat_slam", target, 3.8)
        } else if t < 8.85 {
            ("combat_stance", ARENA_CENTER, 3.0)
        } else if t < 10.90 {
            // Act 4: Twin-Spiral 360° Ultimate Finisher!
            ("combat_spiral", ARENA_CENTER, 3.0)
        } else {
            // Heroic recovery & reset cleanly toward start
            ("combat_stance", self.home, 2.6)
        };

        let delta = (desired_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let dist = delta.length();
        let move_intent = if dist > 0.12 {
            delta / dist * (dist / 0.45).clamp(0.25, 1.0)
        } else {
            Vec3::ZERO
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir: face_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            // Natural speed 0.0 keeps UAF playback at exact 1:1 authored timing!
            clip: Some((clip, 0.0)),
            ..Default::default()
        }
    }
}

struct CombatRivalBehavior {
    clock: Arc<SharedClock>,
    home: DVec3,
    hero_home: DVec3,
}

impl AgentBehavior for CombatRivalBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let (t, _) = self.clock.cycle_time(agent.time.game_end_s);
        let pos = agent.mover.state.position;
        let to_hero = (self.hero_home - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let face_dir = to_hero.normalize_or(Vec3::NEG_Z);

        let (clip, desired_pos, speed) = if (1.05..2.05).contains(&t) {
            ("combat_guard", self.home + DVec3::new(0.0, 0.0, 0.25), 2.5)
        } else if (4.00..5.10).contains(&t) {
            (
                "combat_stagger",
                self.home + DVec3::new(0.0, 0.0, 0.85),
                3.4,
            )
        } else if (7.52..8.65).contains(&t) {
            (
                "combat_stagger",
                self.home + DVec3::new(0.0, 0.0, 1.15),
                4.0,
            )
        } else if (9.30..10.60).contains(&t) {
            ("combat_guard", self.home + DVec3::new(0.0, 0.0, 0.55), 2.6)
        } else {
            ("combat_guard", self.home, 2.4)
        };

        let delta = (desired_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
        let dist = delta.length();
        let move_intent = if dist > 0.14 {
            delta / dist * (dist / 0.45).clamp(0.25, 1.0)
        } else {
            Vec3::ZERO
        };

        AgentMotion {
            input: MoverInputCmd {
                move_intent,
                look_dir: face_dir,
                ..Default::default()
            },
            speeds: Some((speed, speed)),
            clip: Some((clip, 0.0)),
            ..Default::default()
        }
    }
}

/// ECS Director System driving UE6 Niagara `VfxDataChannel` bursts, weapon blade ribbons,
/// crackling lightning chains, and orbiting hero combat presentation!
struct CombatVfxDirector {
    clock: Arc<SharedClock>,
    hero_entity: EntityId,
    rival_entity: EntityId,
    hero_sword_entity: EntityId,
    rival_sword_entity: EntityId,
    vfx_slash: VfxSystemId,
    vfx_volt: VfxSystemId,
    vfx_charge: VfxSystemId,
    vfx_slam: VfxSystemId,
    vfx_spiral: VfxSystemId,
    last_cycle: u32,
    fired_mask: u32,
    last_lightning_t: f64,
    was_hero_ribbon_active: bool,
    was_spiral_ribbon_active: bool,
}

impl CombatVfxDirector {
    fn tick(&mut self, world: &mut World, game_s: f64) {
        let (t, cycle) = self.clock.cycle_time(game_s);
        if cycle != self.last_cycle {
            self.last_cycle = cycle;
            self.fired_mask = 0;
            self.last_lightning_t = -1.0;
        }

        let hero_pos = world.world_position(self.hero_entity).unwrap_or(HERO_START);
        let hero_rot = world
            .get_row(self.hero_entity)
            .map_or(Quat::IDENTITY, |r| r.transform.rot());
        let rival_pos = world
            .world_position(self.rival_entity)
            .unwrap_or(RIVAL_START);
        let hero_sword_pos = world
            .world_position(self.hero_sword_entity)
            .unwrap_or(hero_pos + DVec3::new(0.0, 1.1, 0.6));

        let Some(vfx) = world.resource_mut::<VfxWorld>() else {
            return;
        };

        let mut should_fire = |bit: u32, cond: bool| -> bool {
            if cond && (self.fired_mask & (1u32 << bit)) == 0 {
                self.fired_mask |= 1u32 << bit;
                true
            } else {
                false
            }
        };

        // ---- ACT 1 (0.45..2.25s): Blazing Horizon Slash ----
        if should_fire(0, t >= 1.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slash,
                position: hero_pos + DVec3::new(0.0, 0.05, 0.35),
                rotation: hero_rot,
                scale: 1.15,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(1, t >= 1.28) {
            // Parry spark burst on rival's guard!
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: rival_pos + DVec3::new(0.0, 0.25, -0.35),
                rotation: Quat::IDENTITY,
                scale: 0.72,
                color_tint: [1.2, 0.65, 0.25],
            });
        }

        // ---- ACT 2 (2.80..5.60s): Volt Dash-Blink & Lightning Chain ----
        if should_fire(2, t >= 3.50) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos,
                rotation: hero_rot,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(3, t >= 4.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos.lerp(rival_pos, 0.65),
                rotation: hero_rot,
                scale: 1.25,
                color_tint: [0.9, 1.05, 1.2],
            });
        }

        // Crackling lightning arcs during electric dash charge & impact!
        if (3.10..4.70).contains(&t)
            && (t - self.last_lightning_t >= 0.08 || self.last_lightning_t < 0.0)
        {
            self.last_lightning_t = t;
            let seed = ((t * 1000.0) as u32).wrapping_mul(2654435761);
            // Main hero-blade -> rival chain lightning
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_sword_pos + DVec3::new(0.0, 0.15, 0.0),
                end: rival_pos + DVec3::new(0.0, 1.05, 0.0),
                color_hdr: [4.0, 15.0, 28.0, 1.0],
                width: 0.20,
                jitter_m: 0.42,
                segments: 12,
                lifetime_s: 0.14,
                seed,
            });
            // Secondary fork to wet asphalt ground
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_pos + DVec3::new(0.0, 1.25, 0.0),
                end: hero_pos + DVec3::new(((seed & 255) as f64 / 128.0 - 1.0) * 2.2, 0.05, 1.4),
                color_hdr: [3.0, 11.0, 24.0, 1.0],
                width: 0.12,
                jitter_m: 0.28,
                segments: 8,
                lifetime_s: 0.12,
                seed: seed ^ 0x517cc1b7,
            });
        }

        // ---- ACT 3 (5.60..8.80s): Arcane Nova Charge & Orbital Ground Slam ----
        if should_fire(4, t >= 5.65) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_charge,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(5, t >= 7.62) {
            let impact = DVec3::new(hero_pos.x, 0.0, hero_pos.z + 0.55);
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slam,
                position: impact,
                rotation: Quat::IDENTITY,
                scale: 1.12,
                color_tint: [1.0, 1.0, 1.0],
            });
            // 6 radial golden-cyan shockwave lightning arcs exploding outward across the wet plaza!
            for k in 0..6u32 {
                let ang = (k as f64 / 6.0) * std::f64::consts::TAU + 0.25;
                let end = impact + DVec3::new(ang.cos() * 4.4, 0.12, ang.sin() * 4.4);
                vfx.channel.publish_lightning(VfxLightningEvent {
                    start: impact + DVec3::new(0.0, 0.85, 0.0),
                    end,
                    color_hdr: [14.0, 16.0, 26.0, 1.0],
                    width: 0.18,
                    jitter_m: 0.36,
                    segments: 10,
                    lifetime_s: 0.26,
                    seed: 9001 + k * 97,
                });
            }
        }

        // ---- ACT 4 (8.80..12.0s): Twin-Spiral Ultimate Finisher ----
        if should_fire(6, t >= 8.90) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_spiral,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.08,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if should_fire(7, t >= 10.25) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slash,
                position: hero_pos + DVec3::new(0.0, 0.10, 0.45),
                rotation: hero_rot,
                scale: 1.25,
                color_tint: [1.1, 0.75, 1.15],
            });
            vfx.channel.publish_lightning(VfxLightningEvent {
                start: hero_pos + DVec3::new(0.0, 1.4, 0.0),
                end: rival_pos + DVec3::new(0.0, 1.1, 0.0),
                color_hdr: [20.0, 10.0, 4.0, 1.0],
                width: 0.22,
                jitter_m: 0.45,
                segments: 12,
                lifetime_s: 0.24,
                seed: 7777,
            });
        }

        // ---- Continuous Dual-Edge Weapon Blade Ribbons (zero-lag post-socket sampling!) ----
        let (hero_ribbon_active, hero_ribbon_col, hero_ribbon_age) = if (0.76..1.62).contains(&t) {
            (true, [11.0, 2.2, 0.16, 0.92], 0.34) // Act 1: Molten Crimson-Orange Fire Arc
        } else if (3.35..4.55).contains(&t) {
            (true, [0.35, 5.2, 16.0, 0.92], 0.32) // Act 2: Electric Sapphire-Cyan Volt Arc
        } else if (7.05..7.90).contains(&t) {
            (true, [11.0, 7.2, 1.0, 0.92], 0.34) // Act 3: Solar Gold Orbital Slam Arc
        } else if (8.85..10.95).contains(&t) {
            (true, [12.0, 2.0, 0.22, 0.92], 0.38) // Act 4: Blazing Fire Helix
        } else {
            (false, [0.0; 4], 0.25)
        };
        if hero_ribbon_active && !self.was_hero_ribbon_active {
            vfx.break_ribbon(101);
        }
        self.was_hero_ribbon_active = hero_ribbon_active;
        vfx.set_attached_ribbon(VfxAttachedRibbon {
            trail_id: 101,
            entity: self.hero_sword_entity,
            local_base: Vec3::new(0.0, 0.0, 0.45),
            local_tip: Vec3::new(0.0, 0.0, 1.88),
            color_hdr: hero_ribbon_col,
            max_age_s: hero_ribbon_age,
            style: VfxRibbonStyle::BladeSlash,
            noise_erosion: 0.68,
            core_boost: 1.35,
            active: hero_ribbon_active,
        });

        // Rival's crisp cyan-violet guard trail only during active parry motion
        let rival_ribbon_active = (1.18..1.65).contains(&t) || (9.45..10.25).contains(&t);
        vfx.set_attached_ribbon(VfxAttachedRibbon {
            trail_id: 102,
            entity: self.rival_sword_entity,
            local_base: Vec3::new(0.0, 0.0, 0.42),
            local_tip: Vec3::new(0.0, 0.0, 1.70),
            color_hdr: [0.6, 5.2, 15.0, 0.80],
            max_age_s: 0.24,
            style: VfxRibbonStyle::BladeSlash,
            noise_erosion: 0.65,
            core_boost: 1.25,
            active: rival_ribbon_active,
        });

        // Act 4 Counter-Orbiting Electric Violet-Cyan Dragon Energy Ribbon (paired with Hero's fire blade!)
        let spiral_active = (8.90..10.85).contains(&t);
        if spiral_active && !self.was_spiral_ribbon_active {
            vfx.break_ribbon(103);
        }
        self.was_spiral_ribbon_active = spiral_active;
        if spiral_active {
            let phase = (t - 8.90) as f32;
            let ang = -phase * 8.2; // Counter-rotates against hero's blade!
            let y_base = 0.45 + (phase * 1.1).sin().abs() * 0.9;
            let r_in = 1.25;
            let r_out = 2.15;
            let base = hero_pos
                + DVec3::new(
                    (ang.cos() * r_in) as f64,
                    y_base as f64,
                    (ang.sin() * r_in) as f64,
                );
            let tip = hero_pos
                + DVec3::new(
                    (ang.cos() * r_out) as f64,
                    (y_base + 0.55) as f64,
                    (ang.sin() * r_out) as f64,
                );
            vfx.push_ribbon_sample(
                103,
                base,
                tip,
                [2.4, 5.2, 16.0, 0.90],
                0.38,
                VfxRibbonStyle::BladeSlash,
                0.62,
                1.35,
            );
        }
    }
}

// =============================================================================
// 4. Scene Installer (Called by `afterlight-combat` builder)
// =============================================================================

struct WarriorSpec<'a> {
    name: &'a str,
    rig_id: AssetId,
    home: DVec3,
    yaw: Quat,
    scale: f32,
    armor_albedo: [f32; 4],
    blade_emissive: [f32; 3],
    blade_len: f32,
    hand_joint_idx: u16,
}

fn spawn_combat_warrior(
    builder: &mut SceneBuilder,
    model: &library::Model,
    spec: WarriorSpec<'_>,
    info: &mut Inventory,
) -> Result<(EntityId, EntityId)> {
    let WarriorSpec {
        name,
        rig_id,
        home,
        yaw,
        scale,
        armor_albedo,
        blade_emissive,
        blade_len,
        hand_joint_idx,
    } = spec;
    let assets = builder.assets();
    let draw = DrawDistance::new(160.0, 260.0).unwrap();

    // Clone & tint paintable armor material for distinct cyber-warrior look
    let mut owner = None;
    for part in &model.parts {
        let mat_id = if part.paintable {
            let base = assets
                .get(AssetHandle::<MaterialAsset>::new(part.material))
                .context("missing warrior base material")?;
            let mut m = (*base).clone();
            let mat_name = format!("{name}_Armor");
            m.name = mat_name.clone();
            m.base_color = armor_albedo;
            m.metallic = 0.78;
            m.roughness = 0.28;
            assets.insert_named(&mat_name, m).id
        } else {
            part.material
        };
        let row = EntitySpawnDesc {
            name: name.to_owned(),
            world_position: home,
            rotation: yaw,
            scale: Vec3::splat(scale),
            mesh: part.mesh,
            material: mat_id,
            skeleton: rig_id,
            tags: part.tags | T::MOVABLE | T::PERSISTENT,
            bounds_radius: 1.5 * scale,
            ..Default::default()
        };
        info.record(&row, part.triangles);
        let world = builder.world();
        let id = world.spawn(row)?;
        world.insert_component(id, draw);
        if let Some(parent) = owner {
            world.insert_bundle(
                id,
                (
                    AgentPart(parent),
                    SkinComponent {
                        pose_source: parent,
                    },
                ),
            );
        } else {
            owner = Some(id);
        }
    }
    let warrior = owner.context("empty warrior mesh")?;

    // Build & attach glowing Plasma Greatsword to `hand_r` via UE6-style `BoneSocketAttachment`!
    let hilt_mesh = assets.insert_named(&format!("{name}_HiltMesh"), build_sword_hilt_mesh());
    let blade_mesh = assets.insert_named(
        &format!("{name}_BladeMesh"),
        build_sword_blade_mesh(blade_len),
    );
    let hilt_mat = assets.insert_named(
        &format!("{name}_HiltMat"),
        MaterialAsset {
            name: format!("{name}_HiltMat"),
            shading: ShadingModel::PBR,
            base_color: [0.06, 0.07, 0.09, 1.0],
            metallic: 0.92,
            roughness: 0.24,
            ..Default::default()
        },
    );
    let blade_mat = assets.insert_named(
        &format!("{name}_BladeMat"),
        MaterialAsset {
            name: format!("{name}_BladeMat"),
            shading: ShadingModel::EMITTER,
            base_color: [1.0, 1.0, 1.0, 1.0],
            emissive: blade_emissive,
            roughness: 0.15,
            ..Default::default()
        },
    );

    let socket = BoneSocketAttachment {
        parent: warrior,
        bone_index: hand_joint_idx,
        local_transform: glam::Mat4::from_translation(Vec3::new(0.0, -0.04, 0.04)),
    };

    let world = builder.world();
    let sword_blade = world.spawn(EntitySpawnDesc {
        name: format!("{name}_PlasmaBlade"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: blade_mesh.id,
        material: blade_mat.id,
        tags: T::VISIBLE | T::CLUSTER_LOD | T::MOVABLE | T::PERSISTENT,
        bounds_radius: blade_len * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_blade, draw);
    world.insert_component(sword_blade, socket);

    let sword_hilt = world.spawn(EntitySpawnDesc {
        name: format!("{name}_SwordHilt"),
        world_position: home + DVec3::Y * 1.0,
        rotation: yaw,
        scale: Vec3::splat(scale),
        mesh: hilt_mesh.id,
        material: hilt_mat.id,
        tags: T::VISIBLE | T::CLUSTER_LOD | T::CAST_SHADOW | T::MOVABLE | T::PERSISTENT,
        bounds_radius: 1.0 * scale,
        ..Default::default()
    })?;
    world.insert_component(sword_hilt, draw);
    world.insert_component(sword_hilt, socket);

    Ok((warrior, sword_blade))
}

pub(super) fn install(
    builder: &mut SceneBuilder,
    root: &Path,
    library: &library::Library,
    info: &mut Inventory,
) -> Result<()> {
    // Ground static collider across the entire avenue (`y = 0.0`) so Movers stay rock-solid.
    let ground_ent = builder.world().spawn(EntitySpawnDesc {
        name: "CombatArenaAsphalt".into(),
        world_position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        tags: T::PERSISTENT | T::PHYSICS_CAPABLE | T::STATIC_COLLIDER,
        ..Default::default()
    })?;
    builder.register_physics_body(PhysicsBodySpawn {
        entity: ground_ent,
        position: DVec3::new(ARENA_CENTER.x, -0.25, ARENA_CENTER.z),
        rotation: Quat::IDENTITY,
        kind: BodyKind::Static,
        shape: ColliderShape::Box {
            half_extents: [120.0, 0.25, 120.0],
        }
        .into(),
        mass: 0.0,
        friction: 0.85,
        restitution: 0.0,
        linear_velocity: Vec3::ZERO,
        angular_velocity: Vec3::ZERO,
    });

    let model = library.get("Pico").context("missing Pico model")?;
    let rig = model.rig.context("missing Pico armature")?;
    let mut bank = MotionBank::load_from_dir(&root.join("dispatch"))?;
    append_combat_clips(&mut bank);
    let hand_r_idx = builder
        .assets()
        .get(rig)
        .and_then(|sk| sk.joint_names.iter().position(|n| n == "hand_r"))
        .unwrap_or(8) as u16;
    let bank = Arc::new(bank);
    builder.set_locomotion_for_skeleton(rig, Arc::clone(&bank), TraitStack::default());

    let clock = Arc::new(SharedClock::default());

    // 1. Spawn Hero Cyber-Blademaster (Crimson-Gold Armor + Molten Gold/Orange Plasma Blade)
    let (hero_ent, hero_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "HeroBlademaster",
            rig_id: rig.id,
            home: HERO_START,
            yaw: Quat::IDENTITY,
            scale: 1.22,
            armor_albedo: [0.72, 0.09, 0.14, 1.0],
            blade_emissive: [12.0, 3.0, 0.35],
            blade_len: 1.55,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    let mut hero_mover = MoverComponent::new(hero_ent, HERO_START, Quat::IDENTITY);
    hero_mover.capsule_radius = 0.36;
    hero_mover.capsule_half_height = 0.50;
    builder.add_agent(NpcAgent {
        entity: hero_ent,
        mover: hero_mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(hero_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(CombatHeroBehavior {
            clock: Arc::clone(&clock),
            home: HERO_START,
            rival_pos: RIVAL_START,
        }),
    });

    // 2. Spawn Rival Neon Guardian (Cobalt Armor + Electric Cyan Plasma Blade)
    let rival_yaw = Quat::from_rotation_y(std::f32::consts::PI);
    let (rival_ent, rival_sword) = spawn_combat_warrior(
        builder,
        model,
        WarriorSpec {
            name: "RivalGuardian",
            rig_id: rig.id,
            home: RIVAL_START,
            yaw: rival_yaw,
            scale: 1.20,
            armor_albedo: [0.08, 0.38, 0.82, 1.0],
            blade_emissive: [0.8, 6.8, 16.0],
            blade_len: 1.42,
            hand_joint_idx: hand_r_idx,
        },
        info,
    )?;
    let mut rival_mover = MoverComponent::new(rival_ent, RIVAL_START, rival_yaw);
    rival_mover.capsule_radius = 0.36;
    rival_mover.capsule_half_height = 0.50;
    builder.add_agent(NpcAgent {
        entity: rival_ent,
        mover: rival_mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(rival_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(CombatRivalBehavior {
            clock: Arc::clone(&clock),
            home: RIVAL_START,
            hero_home: HERO_START,
        }),
    });

    // 3. Register UE6 Niagara VFX System presets in `VfxWorld` resource
    let mut vfx = VfxWorld::new();
    let vfx_slash = vfx.register_system(presets::blazing_slash_impact(0.0));
    let vfx_volt = vfx.register_system(presets::volt_dash_burst(0.0));
    let vfx_charge = vfx.register_system(presets::arcane_charge_aura());
    let vfx_slam = vfx.register_system(presets::arcane_nova_slam(0.0));
    let vfx_spiral = vfx.register_system(presets::twin_spiral_vortex(0.0));
    builder.world().insert_resource(vfx);

    // 4. Register Combat VFX Director in ECS `Phase::LateTransform` (right after `BoneSockets`,
    //    so post-socket blade world transforms are already live!)
    let mut director = CombatVfxDirector {
        clock,
        hero_entity: hero_ent,
        rival_entity: rival_ent,
        hero_sword_entity: hero_sword,
        rival_sword_entity: rival_sword,
        vfx_slash,
        vfx_volt,
        vfx_charge,
        vfx_slam,
        vfx_spiral,
        last_cycle: u32::MAX,
        fired_mask: 0,
        last_lightning_t: -1.0,
        was_hero_ribbon_active: false,
        was_spiral_ribbon_active: false,
    };
    let sys_id = builder.systems().add(move |world, ctx, _cmds| {
        director.tick(world, ctx.time.game_end_s);
    });
    builder.systems().set_name(sys_id, "CombatVfxDirector");
    builder.systems().set_phase(sys_id, Phase::LateTransform);

    Ok(())
}
