use super::*;
use engine_mover::{ModeId, MoverInputCmd};
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
use scene_shared::couriers::{self, Courier};

pub const GATES: [(f32, f32, f32); 3] = [(-3., 0.43, 0.38), (6., 1.24, 0.44), (17., 0.84, 0.46)];

struct Patrol {
    lane: f32,
    direction: f32,
    second: bool,
    home: DVec3,
}
impl AgentBehavior for Patrol {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, a: AgentUpdate<'_>) -> AgentMotion {
        let state = &a.mover.state;
        if state.position.y < -2.5 {
            return AgentMotion {
                teleport: Some(self.home),
                ..Default::default()
            };
        }
        let z = state.position.z as f32;
        if z > 216. {
            self.direction = -1.;
        }
        if z < -47. {
            self.direction = 1.;
        }
        let heading = Vec3::Z * self.direction;
        let distance = |i: usize| (GATES[i].0 - z) * self.direction;
        let mut jump = false;
        if state.grounded && state.active_mode == ModeId::Walking {
            self.second = (0.3..2.05).contains(&distance(1));
            jump = self.second || (0.3..1.18).contains(&distance(0));
        } else if self.second && state.jumps == 1 && state.mode_time >= 0.28 {
            jump = true;
            self.second = false;
        }
        let steer = Vec3::X * (self.lane - state.position.x as f32).clamp(-0.5, 0.5);
        AgentMotion {
            input: MoverInputCmd {
                move_intent: (heading + steer).normalize(),
                look_dir: heading,
                sprint_down: true,
                jump_pressed: jump,
                vault_pressed: state.grounded && (1.22..1.68).contains(&distance(2)),
                ..Default::default()
            },
            speeds: Some((1.35, 3.15)),
            ..Default::default()
        }
    }
}

pub fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<()> {
    couriers::spawn(engine, assets, count, |i| {
        let column = i % 6;
        let x = (column as f32 - 2.5) * 1.45;
        let row = i / 6;
        let z = if row < 5 {
            -9. - row as f32 * 3.6
        } else {
            25. + (row - 5) as f32
                * (183. / count.div_ceil(6).saturating_sub(5).max(1) as f32).min(3.05)
        };
        let home = Vec3::new(x, 0., z + 0.25 * (column % 3) as f32).as_dvec3();
        Courier {
            home,
            jade: column % 2 == 0,
            behavior: Box::new(Patrol {
                lane: x,
                direction: 1.,
                second: false,
                home,
            }),
        }
    })
}
