//! Movement patterns, clip selection and reset rules authored for the demo scenes.
use engine_assets::SkeletonAsset;
use engine_core::AssetHandle;
use engine_mover::{MoverInputCmd, TrajectoryPrediction};
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate, RespawnPolicy};
use engine_runtime::scene::SceneBuilder;
use engine_uaf::{MotionBank, MotionWarpingTrait, TraitStack, WarpMode, WarpWindow};
use glam::{DVec3, Quat, Vec3};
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
    fn update(&mut self, npc: AgentUpdate<'_>) -> AgentMotion {
        let t_now = npc.elapsed_s;
        let dt = npc.dt;
        let bank_ref = npc.bank;
        let impact_now = npc.impact;
        let phys_query = npc.query;
        let mut teleport = None;
        if npc.is_dynamic_physics {
            // Authoritative Rapier3D DynamicCharacter physics state -> drives NPC transform + UAF!
            let (mut feet_pos, body_vel) = if let Some((bpos, bvel)) = npc.body {
                (bpos - npc.body_offset, bvel)
            } else {
                (npc.mover.state.position, npc.mover.state.velocity)
            };
            // Safety respawn onto Kinetic Plaza if knocked off the bridge edge or blasted far away
            if feet_pos.y < -6.0 || (feet_pos - self.lane_origin).length() > 26.0 {
                feet_pos = self.lane_origin + DVec3::new(0.0, 1.2, 0.0);
                teleport = Some(feet_pos);
            }
            let grounded = body_vel.y.abs() < 1.35 && feet_pos.y <= self.lane_origin.y + 0.55;
            npc.mover.state.position = feet_pos;
            npc.mover.state.velocity = body_vel;
            npc.mover.state.grounded = grounded;

            // Patrol back & forth across the Kinetic Plaza, spring pads & domino lanes!
            let patrol_t = t_now * 0.48 + self.phase;
            let target_pt = self.lane_origin
                + DVec3::new(
                    (patrol_t.cos() * self.reach) as f64,
                    0.0,
                    (patrol_t.sin() * (self.reach * 0.75)) as f64,
                );
            let to_target = (target_pt - feet_pos).as_vec3();
            let dir_xz = Vec3::new(to_target.x, 0.0, to_target.z).normalize_or_zero();
            let desired_speed = if (self.phase * 10.0) as i32 % 2 == 0 {
                2.55
            } else {
                1.45
            };
            let desired_vel = dir_xz * desired_speed;

            let horiz_vel = Vec3::new(body_vel.x, 0.0, body_vel.z);
            let actual_spd = horiz_vel.length();
            let face_dir = if actual_spd > 0.35 {
                horiz_vel / actual_spd
            } else {
                dir_xz
            };
            if face_dir.length_squared() > 0.01 {
                let target_q = Quat::from_rotation_y(face_dir.x.atan2(face_dir.z));
                npc.mover.state.orientation = npc
                    .mover
                    .state
                    .orientation
                    .slerp(target_q, (dt * 8.0).min(1.0));
            }

            // Choose UAF clip dynamically from real physical velocity & airborne/impact state!
            let (style, clip_nat_spd) = if !grounded {
                ("run", 2.53f32)
            } else if impact_now > 12.0 {
                ("backward", 0.76)
            } else if actual_spd > 1.95 {
                ("run", 2.53)
            } else if actual_spd > 0.25 {
                ("walk", 1.15)
            } else {
                ("slow-walk", 0.56)
            };
            if let Some(bank) = bank_ref {
                npc.uaf.desired_clip_range = bank.sample_range_by_prefix(style);
            }
            npc.uaf.playback_speed = if !grounded {
                1.15
            } else {
                (actual_spd / clip_nat_spd).clamp(0.70, 1.45)
            };

            let mut pred = TrajectoryPrediction {
                desired_speed: actual_spd,
                ..Default::default()
            };
            for (k, t_off) in [0.2f32, 0.4, 0.6].iter().enumerate() {
                pred.points[k] = engine_mover::TrajectoryPoint {
                    time_offset_s: *t_off,
                    local_offset: Vec3::new(0.0, 0.0, actual_spd * *t_off),
                    facing_dir: Vec3::Z,
                };
            }
            return AgentMotion {
                prediction: pred,
                drive: Some(desired_vel),
                teleport,
            };
        }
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
                npc.mover.set_speeds(1.30, 2.75);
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
                npc.mover.set_speeds(1.35, 2.35);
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
                npc.mover.set_speeds(0.98, 2.40);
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
                npc.mover.state.position = target_pos;
                npc.mover.state.velocity = tangent * 1.95;
                npc.mover.state.grounded = true;
                let (style, nat) = if (self.phase * 10.0) as i32 % 2 == 0 {
                    ("jog-left", 2.02f32)
                } else {
                    ("walk-left", 1.17)
                };
                (tangent, tangent, false, false, false, Some(style), nat)
            }
            5 => {
                // Ceremonial plaza strollers smoothly alternating Slow-Walk (0.65 m/s) & Walk (1.20 m/s)
                npc.mover.set_speeds(0.65, 1.20);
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
                npc.mover.set_speeds(1.28, 2.80);
                let cycle = (t_now * 0.16 + self.phase).sin();
                let dir_sign = if cycle >= 0.0 { 1.0 } else { -1.0 };
                let along = self.lane_dir * dir_sign;
                let is_runner = ((self.phase * 10.0) as i32) % 3 == 0;
                if is_runner && ((t_now * 0.35 + self.phase) % 7.0) < 0.04 {
                    npc.mover
                        .queue_layered_move(Box::new(engine_mover::DashMove {
                            direction: along,
                            speed: 4.2,
                            remaining_s: 0.30,
                        }));
                }
                let (style, nat) = if is_runner {
                    ("run", 2.53f32)
                } else {
                    ("walk", 1.15)
                };
                (along, along, false, false, is_runner, Some(style), nat)
            }
        };

        if let (Some(bank), Some(prefix)) = (bank_ref, action_style) {
            npc.uaf.desired_clip_range = bank.sample_range_by_prefix(prefix);
        }

        let warped_rm = if vault_trigger && npc.uaf.last_root_motion.ignore_obstacles {
            Some(npc.uaf.last_root_motion)
        } else {
            None
        };
        let input = MoverInputCmd {
            move_intent,
            look_dir,
            jump_pressed: jump_trigger,
            vault_pressed: vault_trigger,
            sprint_down,
            warped_root_motion: warped_rm,
        };
        let pred: TrajectoryPrediction = if self.role_kind == 4 {
            // Orbiters keep exact circular radius on gear rim while updating facing orientation smoothly
            let yaw = look_dir.x.atan2(look_dir.z);
            npc.mover.state.orientation = Quat::from_rotation_y(yaw);
            TrajectoryPrediction {
                desired_speed: 1.95,
                ..Default::default()
            }
        } else {
            // Pass double-buffered read-only `PhysicsSceneQuery` for real Sweep & Slide adjudication!
            npc.mover.simulate_frame(&input, phys_query, dt)
        };

        let actual_planar =
            Vec3::new(npc.mover.state.velocity.x, 0.0, npc.mover.state.velocity.z).length();
        npc.uaf.playback_speed = if action_style == Some("idle") {
            1.0
        } else {
            (actual_planar / clip_nat_spd.max(0.4)).clamp(0.78, 1.38)
        };

        // Keep linear-lane NPCs smoothly patrolling within their assigned deck/lane corridor
        if self.role_kind != 4 {
            let offset_from_lane = (npc.mover.state.position - self.lane_origin).as_vec3();
            let along = offset_from_lane.dot(self.lane_dir);
            if along.abs() > self.reach {
                let clamped = along.clamp(-self.reach, self.reach);
                npc.mover.state.position = self.lane_origin
                    + (self.lane_dir * clamped).as_dvec3()
                    + DVec3::new(0.0, npc.mover.state.position.y - self.lane_origin.y, 0.0);
            }
            if npc.mover.state.position.y < self.lane_origin.y {
                npc.mover.state.position.y = self.lane_origin.y;
                npc.mover.state.grounded = true;
            }
        }

        AgentMotion {
            prediction: pred,
            ..Default::default()
        }
    }
}
