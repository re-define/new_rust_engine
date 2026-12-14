use crate::mover::{MoverSyncState, ProposedMove, RootMotionDelta};
use glam::Vec3;

#[derive(Clone, Copy, Debug)]
pub enum MixMode {
    Additive,
    Override,
    Blend(f32),
}

/// Independent temporary movement effect layered over the active `MovementMode`
/// (Dash, Knockback, RootMotionWarpMove). Multiple layered moves can overlap & expire automatically.
pub trait LayeredMove: Send + Sync + 'static {
    fn mix_mode(&self) -> MixMode;
    fn generate_move(&mut self, state: &MoverSyncState, dt: f32) -> (ProposedMove, bool);
}

#[derive(Clone, Copy, Debug)]
pub struct DashMove {
    pub direction: Vec3,
    pub speed: f32,
    pub remaining_s: f32,
}

impl LayeredMove for DashMove {
    fn mix_mode(&self) -> MixMode {
        MixMode::Override
    }

    fn generate_move(&mut self, _state: &MoverSyncState, dt: f32) -> (ProposedMove, bool) {
        self.remaining_s -= dt;
        let finished = self.remaining_s <= 0.0;
        let dir = self.direction.normalize_or_zero();
        (
            ProposedMove {
                linear_velocity: dir * self.speed,
                delta_yaw: 0.0,
                ignore_obstacles: false,
                preferred_mode: None,
            },
            finished,
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct KnockbackMove {
    pub velocity: Vec3,
    pub decay: f32,
    pub remaining_s: f32,
}

impl LayeredMove for KnockbackMove {
    fn mix_mode(&self) -> MixMode {
        MixMode::Additive
    }

    fn generate_move(&mut self, _state: &MoverSyncState, dt: f32) -> (ProposedMove, bool) {
        let cur = self.velocity;
        self.velocity *= (-self.decay * dt).exp();
        self.remaining_s -= dt;
        (
            ProposedMove {
                linear_velocity: cur,
                delta_yaw: 0.0,
                ignore_obstacles: false,
                preferred_mode: None,
            },
            self.remaining_s <= 0.0,
        )
    }
}

/// Carries skewed/warped root motion emitted by UAF `MotionWarpingTrait` into Mover 2.0 adjudication.
#[derive(Clone, Copy, Debug)]
pub struct RootMotionWarpMove {
    pub delta: RootMotionDelta,
    pub blend_weight: f32,
}

impl LayeredMove for RootMotionWarpMove {
    fn mix_mode(&self) -> MixMode {
        MixMode::Blend(self.blend_weight)
    }

    fn generate_move(&mut self, _state: &MoverSyncState, dt: f32) -> (ProposedMove, bool) {
        let inv_dt = 1.0 / dt.max(1e-4);
        (
            ProposedMove {
                linear_velocity: self.delta.translation * inv_dt,
                delta_yaw: self.delta.yaw_delta,
                ignore_obstacles: self.delta.ignore_obstacles,
                preferred_mode: None,
            },
            true, // single-frame root motion consumption
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mover::{MoverComponent, MoverInputCmd};
    use engine_core::EntityId;
    use glam::{DVec3, Quat};

    #[test]
    fn mover_modes_layered_dash_and_trajectory() {
        let mut mover = MoverComponent::new(EntityId::new(1, 1), DVec3::ZERO, Quat::IDENTITY);
        let input = MoverInputCmd {
            move_intent: Vec3::new(0.0, 0.0, 1.0),
            sprint_down: true,
            ..Default::default()
        };
        use engine_core::time::{EngineClock, FrameInput};
        let mut clock = EngineClock::default();
        let pred = mover.simulate_frame(&input, None, clock.advance(FrameInput::BENCHMARK).steps);
        assert!(pred.desired_speed > 5.0);
        assert!(mover.state.position.z > 0.0);

        mover.queue_layered_move(Box::new(DashMove {
            direction: Vec3::X,
            speed: 12.0,
            remaining_s: 0.1,
        }));
        mover.simulate_frame(
            &MoverInputCmd::default(),
            None,
            clock.advance(FrameInput::BENCHMARK).steps,
        );
        assert!(mover.state.position.x > 0.15);
    }
}
