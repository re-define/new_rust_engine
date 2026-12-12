//! Movement patterns, clip selection and reset rules authored for the demo scenes.
use engine_assets::SkeletonAsset;
use engine_core::AssetHandle;
use engine_mover::MoverInputCmd;
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate, RespawnPolicy};
use engine_runtime::scene::SceneBuilder;
use engine_uaf::{MotionBank, MotionWarpingTrait, TraitStack, WarpMode, WarpWindow};
use glam::{DVec3, Vec3};
use std::sync::Arc;

pub fn install_locomotion(
    builder: &mut SceneBuilder,
    bank: Arc<MotionBank>,
    skeleton: Option<AssetHandle<SkeletonAsset>>,
) {
    let mut warper = MotionWarpingTrait::default();
    warper
        .windows
        .push(WarpWindow::new("VaultApex", 0.28, 0.78, WarpMode::SkewWarp));
    builder.set_locomotion(bank, skeleton, TraitStack::default_locomotion(warper));
}

/// Optional scene-configured arena bounds for recycling out-of-bounds dynamic physics props.
#[derive(Clone, Copy, Debug)]
pub struct PropRespawnBounds {
    pub min_y: f64,
    pub max_abs_x: f64,
    pub max_abs_z: f64,
    pub respawn_anchor: DVec3,
}

impl PropRespawnBounds {
    pub fn into_policy(self) -> RespawnPolicy {
        Box::new(move |entity, pos| {
            (pos.y < self.min_y || pos.x.abs() > self.max_abs_x || pos.z.abs() > self.max_abs_z)
                .then(|| self.respawn_anchor + DVec3::X * ((entity.index % 9) as f64 - 4.0) * 1.6)
        })
    }
}

pub struct StudioBehavior {
    role_kind: u8,
    lane_origin: DVec3,
    lane_dir: Vec3,
    reach: f32,
    phase: f32,
}

impl StudioBehavior {
    pub fn new(role_kind: u8, lane_origin: DVec3, lane_dir: Vec3, reach: f32, phase: f32) -> Self {
        Self {
            role_kind,
            lane_origin,
            lane_dir,
            reach,
            phase,
        }
    }
}

impl AgentBehavior for StudioBehavior {
    fn parallel_safe(&self) -> bool {
        true
    }

    fn update(&mut self, npc: AgentUpdate<'_>) -> AgentMotion {
        let t_now = npc.elapsed_s;
        let mut dash = None;
        let speeds;
        let (
            move_intent,
            look_dir,
            jump_trigger,
            vault_trigger,
            sprint_down,
            action_style,
            clip_nat_spd,
        ) = match self.role_kind {
            0 => {
                // Parkour Hurdlers: natural 2.75 m/s sprint matching `run_42/43` (2.53 m/s) + rhythmic jog recovery
                speeds = (1.30, 2.75);
                let cycle = (t_now * 0.22 + self.phase).sin();
                let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                let along = self.lane_dir * dir_sign;
                let phase_mod = (t_now * 0.72 + self.phase).rem_euclid(5.2);
                let vault = phase_mod > 2.4 && phase_mod < 2.48;
                let sprinting = (0.65..4.55).contains(&phase_mod);
                let (style, nat) = if sprinting {
                    ("run", 2.53f32)
                } else {
                    ("walk", 1.15)
                };
                (along, along, false, vault, sprinting, Some(style), nat)
            }
            1 => {
                // Gap Leapers on Stepping Stones: crisp 2.35 m/s jog/run + rhythmic leaps
                speeds = (1.35, 2.35);
                let cycle = (t_now * 0.24 + self.phase).sin();
                let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                let along = self.lane_dir * dir_sign;
                let jump = ((t_now * 0.58 + self.phase) % 3.6) < 0.06;
                let (style, nat) = if dir_sign > 0.0 {
                    ("run", 2.53f32)
                } else {
                    ("jog-left", 2.02)
                };
                (along, along, jump, false, true, Some(style), nat)
            }
            3 => {
                // Tactical combat strafe & backward retreat facing the Central Spire (1.0 m/s foot-locked!)
                speeds = (0.98, 2.40);
                let fwd = self.lane_dir.normalize_or_zero();
                let right = Vec3::Y.cross(fwd).normalize_or_zero();
                let seg = ((t_now * 0.34 + self.phase).rem_euclid(4.0)) as u32;
                match seg {
                    0 => (
                        right,
                        fwd,
                        false,
                        false,
                        false,
                        Some("strafe-right"),
                        1.00f32,
                    ),
                    1 => (-right, fwd, false, false, false, Some("strafe-left"), 1.00),
                    2 => (
                        -fwd * 0.80,
                        fwd,
                        false,
                        false,
                        false,
                        Some("backward"),
                        0.76,
                    ),
                    _ => (Vec3::ZERO, fwd, false, false, false, Some("idle"), 1.00),
                }
            }
            4 => {
                // Circular orbit around giant spinning Clockwork Gears at foot-locked 1.95 m/s!
                let radius = self.reach.max(2.5);
                let omega = 1.95 / radius;
                let ang = t_now * omega + self.phase;
                let tangent = Vec3::new(-ang.sin(), 0.0, ang.cos());
                let target_pos = self.lane_origin
                    + DVec3::new(
                        (ang.cos() * radius) as f64,
                        0.0,
                        (ang.sin() * radius) as f64,
                    );
                speeds = (1.95, 2.5);
                let steering = (tangent
                    + ((target_pos - npc.mover.state.position).as_vec3() * 0.6))
                    .normalize_or_zero();
                let (style, nat) = if (self.phase * 10.0) as i32 % 2 == 0 {
                    ("jog-left", 2.02f32)
                } else {
                    ("walk-left", 1.17)
                };
                (steering, tangent, false, false, false, Some(style), nat)
            }
            6 => {
                speeds = (1.35, 2.55);
                let a = t_now * 0.48 + self.phase;
                let target = self.lane_origin
                    + Vec3::new(a.cos(), 0., a.sin()).as_dvec3() * f64::from(self.reach);
                let d = (target - npc.mover.state.position).as_vec3();
                let dir = Vec3::new(d.x, 0., d.z).normalize_or_zero();
                (dir, dir, false, false, true, Some("run"), 2.53)
            }
            5 => {
                // Ceremonial plaza strollers smoothly alternating Slow-Walk (0.65 m/s) & Walk (1.20 m/s)
                speeds = (0.65, 1.20);
                let sgn = if (t_now * 0.16 + self.phase).sin() >= 0.0 {
                    1.0
                } else {
                    -1.0
                };
                let d = self.lane_dir * sgn;
                let brisk = ((t_now * 0.20 + self.phase).rem_euclid(4.0)) > 2.4;
                if brisk {
                    (d, d, false, false, true, Some("walk"), 1.15f32)
                } else {
                    (d, d, false, false, false, Some("slow-walk"), 0.56f32)
                }
            }
            _ => {
                // Role 2: Viaduct Sidewalk Walkers (1.28 m/s) & Runners (2.80 m/s) — zero foot slide!
                speeds = (1.28, 2.80);
                let cycle = (t_now * 0.16 + self.phase).sin();
                let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                let along = self.lane_dir * dir_sign;
                let is_runner = ((self.phase * 10.0) as i32) % 3 == 0;
                if is_runner && ((t_now * 0.35 + self.phase) % 7.0) < 0.04 {
                    dash = Some(engine_mover::DashMove {
                        direction: along,
                        speed: 4.2,
                        remaining_s: 0.30,
                    });
                }
                let (style, nat) = if is_runner {
                    ("run", 2.53f32)
                } else {
                    ("walk", 1.15)
                };
                (along, along, false, false, is_runner, Some(style), nat)
            }
        };

        let off = (npc.mover.state.position - self.lane_origin).as_vec3();
        let along = off.dot(self.lane_dir);
        let mut intent = move_intent;
        if self.role_kind != 4
            && self.role_kind != 6
            && along.abs() >= self.reach
            && along * intent.dot(self.lane_dir) > 0.
        {
            intent -= self.lane_dir * intent.dot(self.lane_dir);
        }
        let vault = self.role_kind == 0
            && npc.mover.state.grounded
            && npc
                .query
                .is_some_and(|q| npc.mover.probe_vault(intent, q).is_some());
        AgentMotion {
            input: MoverInputCmd {
                move_intent: intent,
                look_dir,
                jump_pressed: jump_trigger,
                vault_pressed: vault || vault_trigger,
                sprint_down,
                ..Default::default()
            },
            speeds: Some(speeds),
            dash,
            clip: action_style.map(|s| (s, clip_nat_spd)),
            teleport: (off.y < -5.0 || off.length() > self.reach.max(10.) * 3. + 12.)
                .then_some(self.lane_origin + DVec3::Y * 0.1),
        }
    }
}
