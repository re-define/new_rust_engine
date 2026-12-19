use crate::mover::{MoverSyncState, ProposedMove};
use glam::Vec3;

pub use engine_core::motion::MotionMix as MixMode;

/// Clone the concrete layer, including its timer and decay, for resimulation.
pub trait SnapshotLayer {
    fn snapshot(&self) -> Box<dyn LayeredMove>;
}
impl<T: LayeredMove + Clone> SnapshotLayer for T {
    fn snapshot(&self) -> Box<dyn LayeredMove> {
        Box::new(self.clone())
    }
}
impl Clone for Box<dyn LayeredMove> {
    fn clone(&self) -> Self {
        self.as_ref().snapshot()
    }
}

/// Extensible semantic flags carried by a `LayeredMove` (replaces concrete `is_dash()` checks).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayerFlags(pub u32);

impl LayerFlags {
    pub const NONE: Self = Self(0);
    pub const DASH: Self = Self(1 << 0);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for LayerFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

/// Independent temporary movement effect layered over the active `MovementMode`
/// (Dash, Knockback, WindPush, etc.). Multiple layered moves can overlap & expire automatically.
pub trait LayeredMove: SnapshotLayer + Send + Sync + 'static {
    fn flags(&self) -> LayerFlags {
        LayerFlags::NONE
    }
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
    fn flags(&self) -> LayerFlags {
        LayerFlags::DASH
    }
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
            },
            finished,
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
