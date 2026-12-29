//! Shared combat loop clock and choreographed Hero / Rival `AgentBehavior` state machines.

use super::{ARENA_CENTER, CYCLE_SECONDS};
use engine_sim::authoring::MoverInputCmd;
use engine_sim::{AgentBehavior, AgentMotion, AgentUpdate};
use glam::{DVec3, Vec3};
use std::sync::{Arc, OnceLock};

#[derive(Default)]
pub(super) struct SharedClock {
    start_s: OnceLock<f64>,
}

impl SharedClock {
    pub(super) fn cycle_time(&self, game_s: f64) -> (f64, u32) {
        let t0 = *self.start_s.get_or_init(|| game_s);
        let elapsed = (game_s - t0).max(0.0);
        let cycle = (elapsed / CYCLE_SECONDS).floor() as u32;
        (elapsed % CYCLE_SECONDS, cycle)
    }
}

fn approach_motion(
    pos: DVec3,
    desired_pos: DVec3,
    deadzone: f32,
    face_dir: Vec3,
    speed: f32,
    clip: &'static str,
) -> AgentMotion {
    let delta = (desired_pos - pos).as_vec3() * Vec3::new(1.0, 0.0, 1.0);
    let dist = delta.length();
    let move_intent = if dist > deadzone {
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

pub(super) struct CombatHeroBehavior {
    pub(super) clock: Arc<SharedClock>,
    pub(super) home: DVec3,
    pub(super) rival_pos: DVec3,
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

        approach_motion(pos, desired_pos, 0.12, face_dir, speed, clip)
    }
}

pub(super) struct CombatRivalBehavior {
    pub(super) clock: Arc<SharedClock>,
    pub(super) home: DVec3,
    pub(super) hero_home: DVec3,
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

        approach_motion(pos, desired_pos, 0.14, face_dir, speed, clip)
    }
}
