//! ECS `Phase::LateTransform` director driving UE6 Niagara bursts, crackling lightning chains,
//! and post-socket weapon blade ribbons across the 4 combat acts.

use super::{HERO_START, RIVAL_START, choreography::SharedClock};
use engine_sim::authoring::{
    EntityId, VfxAttachedRibbon, VfxBurstEvent, VfxLightningEvent, VfxRibbonStyle, VfxSystemId,
    VfxWorld, World,
};
use glam::{DVec3, Quat, Vec3};
use std::sync::Arc;

#[derive(Clone, Copy)]
struct ArenaPoses {
    hero_pos: DVec3,
    hero_rot: Quat,
    rival_pos: DVec3,
    hero_sword_pos: DVec3,
}

/// ECS Director System driving UE6 Niagara `VfxDataChannel` bursts, weapon blade ribbons,
/// crackling lightning chains, and orbiting hero combat presentation.
pub(super) struct CombatVfxDirector {
    pub(super) clock: Arc<SharedClock>,
    pub(super) hero_entity: EntityId,
    pub(super) rival_entity: EntityId,
    pub(super) hero_sword_entity: EntityId,
    pub(super) rival_sword_entity: EntityId,
    pub(super) vfx_slash: VfxSystemId,
    pub(super) vfx_volt: VfxSystemId,
    pub(super) vfx_charge: VfxSystemId,
    pub(super) vfx_slam: VfxSystemId,
    pub(super) vfx_spiral: VfxSystemId,
    pub(super) last_cycle: u32,
    pub(super) fired_mask: u32,
    pub(super) last_lightning_t: f64,
    pub(super) was_hero_ribbon_active: bool,
    pub(super) was_spiral_ribbon_active: bool,
}

impl CombatVfxDirector {
    #[inline]
    fn should_fire(&mut self, bit: u32, cond: bool) -> bool {
        if cond && (self.fired_mask & (1u32 << bit)) == 0 {
            self.fired_mask |= 1u32 << bit;
            true
        } else {
            false
        }
    }

    pub(super) fn tick(&mut self, world: &mut World, game_s: f64) {
        let (t, cycle) = self.clock.cycle_time(game_s);
        if cycle != self.last_cycle {
            self.last_cycle = cycle;
            self.fired_mask = 0;
            self.last_lightning_t = -1.0;
        }

        let hero_pos = world.world_position(self.hero_entity).unwrap_or(HERO_START);
        let poses = ArenaPoses {
            hero_pos,
            hero_rot: world
                .get_row(self.hero_entity)
                .map_or(Quat::IDENTITY, |r| r.transform.rot()),
            rival_pos: world
                .world_position(self.rival_entity)
                .unwrap_or(RIVAL_START),
            hero_sword_pos: world
                .world_position(self.hero_sword_entity)
                .unwrap_or(hero_pos + DVec3::new(0.0, 1.1, 0.6)),
        };

        let Some(vfx) = world.resource_mut::<VfxWorld>() else {
            return;
        };

        self.tick_act_events(vfx, t, poses);
        self.tick_ribbons(vfx, t, poses.hero_pos);
    }

    fn tick_act_events(&mut self, vfx: &mut VfxWorld, t: f64, poses: ArenaPoses) {
        let ArenaPoses {
            hero_pos,
            hero_rot,
            rival_pos,
            hero_sword_pos,
        } = poses;

        // ---- ACT 1 (0.45..2.25s): Blazing Horizon Slash ----
        if self.should_fire(0, t >= 1.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_slash,
                position: hero_pos + DVec3::new(0.0, 0.05, 0.35),
                rotation: hero_rot,
                scale: 1.15,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if self.should_fire(1, t >= 1.28) {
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
        if self.should_fire(2, t >= 3.50) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos,
                rotation: hero_rot,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if self.should_fire(3, t >= 4.02) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_volt,
                position: hero_pos.lerp(rival_pos, 0.65),
                rotation: hero_rot,
                scale: 1.25,
                color_tint: [0.9, 1.05, 1.2],
            });
        }
        self.tick_volt_lightning(vfx, t, hero_pos, rival_pos, hero_sword_pos);

        // ---- ACT 3 (5.60..8.80s): Arcane Nova Charge & Orbital Ground Slam ----
        if self.should_fire(4, t >= 5.65) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_charge,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.05,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if self.should_fire(5, t >= 7.62) {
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
        if self.should_fire(6, t >= 8.90) {
            vfx.channel.publish_burst(VfxBurstEvent {
                system: self.vfx_spiral,
                position: DVec3::new(hero_pos.x, 0.0, hero_pos.z),
                rotation: Quat::IDENTITY,
                scale: 1.08,
                color_tint: [1.0, 1.0, 1.0],
            });
        }
        if self.should_fire(7, t >= 10.25) {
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
    }

    fn tick_volt_lightning(
        &mut self,
        vfx: &mut VfxWorld,
        t: f64,
        hero_pos: DVec3,
        rival_pos: DVec3,
        hero_sword_pos: DVec3,
    ) {
        // Crackling lightning arcs during electric dash charge & impact!
        if !(3.10..4.70).contains(&t)
            || (t - self.last_lightning_t < 0.08 && self.last_lightning_t >= 0.0)
        {
            return;
        }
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

    fn tick_ribbons(&mut self, vfx: &mut VfxWorld, t: f64, hero_pos: DVec3) {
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
            vfx.push_ribbon_sample(engine_sim::authoring::VfxRibbonSample {
                trail_id: 103,
                base,
                tip,
                color_hdr: [2.4, 5.2, 16.0, 0.90],
                max_age_s: 0.38,
                style: VfxRibbonStyle::BladeSlash,
                noise_erosion: 0.62,
                core_boost: 1.35,
            });
        }
    }
}
