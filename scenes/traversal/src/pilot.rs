use super::*;
use engine_mover::{DashMove, ModeId, MoverInputCmd};
use engine_runtime::{
    PlayerInput,
    runtime::{AgentBehavior, AgentMotion, AgentUpdate},
    telemetry::input_keys::*,
};

pub(super) fn manual(input: PlayerInput) -> bool {
    [
        KEY_W, KEY_A, KEY_S, KEY_D, KEY_SPACE, KEY_C, KEY_CTRL, KEY_X, KEY_R,
    ]
    .into_iter()
    .any(|k| input.pressed(k) || input.held(k))
}

pub(super) struct Pilot {
    home: DVec3,
    demo: bool,
    elapsed: f32,
    slide_requested: bool,
    jumped: bool,
    second: bool,
    dash_requested: bool,
    cooldown: f32,
    finish: f32,
    waypoint: usize,
}
impl Pilot {
    pub fn new(home: DVec3) -> Self {
        Self {
            home,
            demo: true,
            elapsed: 0.,
            slide_requested: false,
            jumped: false,
            second: false,
            dash_requested: false,
            cooldown: 0.,
            finish: 0.,
            waypoint: 0,
        }
    }
    fn reset(&mut self, demo: bool) -> AgentMotion {
        *self = Self::new(self.home);
        self.demo = demo;
        AgentMotion {
            teleport: Some(self.home),
            ..Default::default()
        }
    }
    fn dash(&mut self, dir: Vec3) -> Option<DashMove> {
        if self.cooldown > 0. {
            return None;
        }
        self.cooldown = 0.85;
        Some(DashMove {
            direction: dir,
            speed: 12.5,
            remaining_s: 0.20,
        })
    }
    fn play(&mut self, agent: AgentUpdate<'_>, keys: PlayerInput) -> AgentMotion {
        let axis = |a, b| (i32::from(keys.held(a)) - i32::from(keys.held(b))) as f32;
        let right = keys.forward.cross(Vec3::Y);
        let intent =
            (keys.forward * axis(KEY_W, KEY_S) + right * axis(KEY_D, KEY_A)).clamp_length_max(1.);
        let state = &agent.mover.state;
        let dash = if keys.pressed(KEY_X) && state.active_mode == ModeId::Walking {
            self.dash(
                intent
                    .try_normalize()
                    .unwrap_or(state.orientation * Vec3::Z),
            )
        } else {
            None
        };
        AgentMotion {
            input: MoverInputCmd {
                move_intent: intent,
                look_dir: intent,
                auto_traverse: true,
                sprint_down: keys.held(KEY_SHIFT),
                jump_pressed: keys.pressed(KEY_SPACE),
                slide_pressed: keys.pressed(KEY_C) || keys.pressed(KEY_CTRL),
                ..Default::default()
            },
            speeds: Some((2.7, 5.1)),
            dash,
            ..Default::default()
        }
    }

    /// Script only jump, slide and dash inputs. Neither ledge has a scripted trigger.
    fn demonstrate(&mut self, a: AgentUpdate<'_>) -> AgentMotion {
        self.elapsed += a.time.input.dt();
        let state = &a.mover.state;
        let z = state.position.z as f32;
        if z > course::STOP - 0.7 || self.finish > 0. {
            self.finish += a.time.input.dt();
            if self.finish > 0.48 {
                // Go around the stop wall, cross both outdoor obstacles, then
                // return on the separate side lane. No teleport between cells.
                let waypoints = [
                    (4.35, 37.4),
                    (4.35, 43.),
                    (0., 48.),
                    (0., course::TURN),
                    (-4.62, course::TURN),
                    (-4.62, 0.),
                    (0., 0.),
                ];
                let feet = state.position.as_vec3().with_y(0.);
                while let Some(&(x, z)) = waypoints.get(self.waypoint) {
                    let delta = Vec3::new(x, 0., z) - feet;
                    if delta.length() < 0.49 {
                        self.waypoint += 1;
                        continue;
                    }
                    let dir = delta.normalize();
                    return AgentMotion {
                        input: MoverInputCmd {
                            move_intent: dir,
                            look_dir: dir,
                            auto_traverse: true,
                            sprint_down: true,
                            ..Default::default()
                        },
                        speeds: Some((3.25, if self.waypoint >= 4 { 7.3 } else { 5.2 })),
                        ..Default::default()
                    };
                }
                return self.reset(true);
            }
        }
        let mut cmd = MoverInputCmd {
            move_intent: if self.elapsed < 0.65 {
                Vec3::ZERO
            } else {
                Vec3::Z
            },
            look_dir: Vec3::Z,
            auto_traverse: true,
            sprint_down: z > 14.,
            ..Default::default()
        };
        if state.grounded && z >= course::TUNNEL_START - 1.45 && !self.slide_requested {
            cmd.slide_pressed = true;
            self.slide_requested = true;
        }
        if state.grounded && z >= course::HIGH_BAR - 2.66 && !self.jumped {
            cmd.jump_pressed = true;
            self.jumped = true;
        } else if self.jumped && state.jumps == 1 && state.mode_time >= 0.29 && !self.second {
            cmd.jump_pressed = true;
            self.second = true;
        }
        let dash = if state.grounded && !self.dash_requested && z >= course::BOOST {
            self.dash_requested = true;
            self.dash(Vec3::Z)
        } else {
            None
        };
        AgentMotion {
            input: cmd,
            speeds: Some((3.25, 4.2)),
            dash,
            ..Default::default()
        }
    }
}

impl AgentBehavior for Pilot {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let Some(input) = agent.player else {
            return AgentMotion::default();
        };
        if input.pressed(KEY_T) {
            return self.reset(true);
        }
        if manual(input) {
            self.demo = false;
        }
        if input.pressed(KEY_R) || agent.mover.state.position.y < -3. {
            return self.reset(self.demo);
        }
        self.cooldown = (self.cooldown - agent.time.input.dt()).max(0.);
        if self.demo {
            self.demonstrate(agent)
        } else {
            self.play(agent, input)
        }
    }
}
