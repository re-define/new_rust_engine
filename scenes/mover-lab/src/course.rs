//! Intent only. Both directions use the same obstacle geometry.
use engine_mover::{ModeId, MoverInputCmd};
use engine_runtime::runtime::{AgentBehavior, AgentMotion, AgentUpdate};
use glam::{DVec3, Vec3};

pub const LOW: f32 = -6.5;
pub const HIGH: f32 = -0.4;
pub const RAIL: f32 = 7.15;
pub const START: f32 = -11.;
pub const END: f32 = 11.7;
pub const GATES: [(f32, f32, f32); 3] = [(LOW, 0.46, 0.35), (HIGH, 1.36, 0.42), (RAIL, 0.83, 0.50)];

pub struct Runner {
    pub lane: f32,
    pub delay: f32,
    pub direction: f32,
    pub pause: f32,
    pub second_jump: bool,
}

impl Runner {
    pub fn new(lane: f32, delay: f32) -> Self {
        Self {
            lane,
            delay,
            direction: 1.,
            pause: 0.,
            second_jump: false,
        }
    }
}
impl AgentBehavior for Runner {
    fn parallel_safe(&self) -> bool {
        true
    }
    fn update(&mut self, agent: AgentUpdate<'_>) -> AgentMotion {
        let s = &agent.mover.state;
        let z = s.position.z as f32;
        if s.position.y < -3. {
            self.direction = 1.;
            self.second_jump = false;
            return AgentMotion {
                teleport: Some(DVec3::new(self.lane as f64, 0., START as f64)),
                ..Default::default()
            };
        }
        if (self.direction > 0. && z >= END) || (self.direction < 0. && z <= START) {
            self.direction = -self.direction;
            self.pause = 0.48;
            self.second_jump = false;
        }
        self.pause = (self.pause - agent.dt).max(0.);
        let dir = Vec3::Z * self.direction;
        let local_time = agent.elapsed_s - self.delay;
        if local_time < 0.6 || self.pause > 0. || agent.query.is_none() {
            return AgentMotion {
                input: MoverInputCmd {
                    look_dir: dir,
                    ..Default::default()
                },
                ..Default::default()
            };
        }
        let ahead = |target: f32| (target - z) * self.direction;
        let mut jump = false;
        if s.grounded && s.active_mode == ModeId::Walking {
            self.second_jump = (0.3..=2.02).contains(&ahead(HIGH));
            jump = self.second_jump || (0.30..=1.16).contains(&ahead(LOW));
        } else if self.second_jump && s.jumps == 1 && s.mode_time >= 0.28 {
            jump = true;
            self.second_jump = false;
        }
        let vault = s.grounded && (1.25..=1.66).contains(&ahead(RAIL));
        let steering =
            (dir + Vec3::X * (self.lane - s.position.x as f32).clamp(-0.45, 0.45)).normalize();
        AgentMotion {
            input: MoverInputCmd {
                move_intent: steering,
                look_dir: dir,
                jump_pressed: jump,
                vault_pressed: vault,
                sprint_down: local_time > 1.35,
                ..Default::default()
            },
            speeds: Some((1.35, 3.25)),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{box_body, lane};
    use engine_core::EntityId;
    use engine_mover::MoverComponent;
    use engine_physics::{
        BodyKind, PhysicsBackend, PhysicsInputBuffer, PhysicsOutputBuffer, PhysicsSceneQuery,
        RapierBackend,
    };
    use glam::Quat;

    fn course(ceiling: bool) -> PhysicsOutputBuffer {
        let mut backend = RapierBackend::new();
        let mut input = PhysicsInputBuffer::default();
        let mut block = |z: f32, y: f32, h: f32, d: f32| {
            let id = EntityId::new(input.spawn_bodies.len() as u32 + 1, 1);
            input.spawn_bodies.push(box_body(
                id,
                BodyKind::Static,
                DVec3::new(0., y as f64, z as f64),
                Vec3::new(78., h, d),
            ));
        };
        block(0., -0.07, 0.14, 29.);
        for (z, h, d) in GATES {
            block(z, h / 2., h, d);
        }
        if ceiling {
            block(RAIL, 2.35, 0.1, 1.5);
        }
        backend.advance(&input, 1. / 60., 1);
        let mut out = PhysicsOutputBuffer::default();
        backend.write_outputs(&mut out);
        out
    }
    fn run(query: &dyn PhysicsSceneQuery, x: f32, delay: f32, hz: usize) {
        let mut controller = Runner::new(x, delay);
        let mut mover = MoverComponent::new(
            EntityId::new(100, 1),
            DVec3::new(x as f64, 0., START as f64),
            Quat::IDENTITY,
        );
        let dt = 1. / hz as f32;
        let mut events = Vec::new();
        let mut passed = [false; 3];
        let mut returning = false;
        for f in 0..(19 * hz) {
            let elapsed_s = f as f32 * dt;
            let cmd = controller.update(AgentUpdate {
                mover: &mover,
                query: Some(query),
                elapsed_s,
                dt,
                impact: 0.,
            });
            assert!(cmd.teleport.is_none());
            if let Some((a, b)) = cmd.speeds {
                mover.set_speeds(a, b);
            }
            mover.simulate_frame(&cmd.input, Some(query), dt);
            let s = &mover.state;
            let y = s.position.y as f32;
            let z = s.position.z as f32;
            if mover.events.jump > 0 {
                events.push(mover.events.jump);
            }
            if mover.events.vault_started {
                events.push(3);
            }
            if mover.events.landed {
                events.push(0);
            }
            for (i, (center, h, d)) in GATES.iter().copied().enumerate() {
                if (center - z).abs() < d / 2. {
                    assert!(y >= h - 0.001, "{hz} Hz at {z} feet {y} below {h}");
                    passed[i] = true;
                }
            }
            if !returning && z >= END && s.grounded {
                assert_eq!(events, [1, 0, 1, 2, 0, 3, 0]);
                assert_eq!(passed, [true; 3]);
                events.clear();
                passed.fill(false);
                returning = true;
            } else if returning && z <= START && s.grounded {
                assert_eq!(events, [3, 0, 1, 2, 0, 1, 0]);
                assert_eq!(passed, [true; 3]);
                return;
            }
        }
        panic!("stuck at {:?} {hz} Hz {events:?}", mover.state.position);
    }
    #[test]
    fn solo_course_at_different_frame_rates() {
        let world = course(false);
        for hz in [60, 30, 144] {
            run(world.query_snapshot.as_deref().unwrap(), 0., 0., hz);
        }
    }
    #[test]
    fn thirty_six_staggered_runners_finish_the_course() {
        let world = course(false);
        for i in 0..36 {
            run(
                world.query_snapshot.as_deref().unwrap(),
                lane(i, 36),
                (i % 6) as f32 * 0.2,
                60,
            );
        }
    }
    #[test]
    fn vault_checks_height_and_headroom() {
        let check = |ceiling, z| {
            let world = course(ceiling);
            let mover = MoverComponent::new(
                EntityId::new(100, 1),
                DVec3::new(0., 0., z as f64 - 1.6),
                Quat::IDENTITY,
            );
            mover
                .probe_vault(Vec3::Z, world.query_snapshot.as_deref().unwrap())
                .is_some()
        };
        assert!(check(false, RAIL));
        assert!(!check(true, RAIL));
        assert!(!check(false, HIGH));
    }

    #[test]
    fn rigid_ball_hits_character_without_writing_back_its_root() {
        let mut backend = RapierBackend::new();
        let mut input = PhysicsInputBuffer::default();
        let id = EntityId::new(101, 1);
        let ball = EntityId::new(102, 1);
        let mover = MoverComponent::new(id, DVec3::ZERO, Quat::IDENTITY);
        let mut proxy = box_body(id, BodyKind::Kinematic, mover.body_offset(), Vec3::ONE);
        proxy.shape = engine_assets::ColliderShape::CapsuleY {
            half_height: mover.capsule_half_height,
            radius: mover.capsule_radius,
        };
        input.spawn_bodies.push(proxy);
        input
            .spawn_bodies
            .push(crate::contact_ball(ball, DVec3::new(-1.74, 1.64, 0.)));
        let mut out = PhysicsOutputBuffer::default();
        let mut hit = false;
        for _ in 0..30 {
            backend.advance(&input, 1. / 60., 1);
            input.spawn_bodies.clear();
            backend.write_outputs(&mut out);
            assert_eq!(out.dynamic_transforms.len(), 1);
            assert_eq!(out.dynamic_transforms[0].0, ball);
            hit |= out.contacts.iter().any(|contact| {
                (contact.entity_a == id || contact.entity_b == id) && contact.impulse >= 2.
            });
        }
        assert!(hit);
    }
}
