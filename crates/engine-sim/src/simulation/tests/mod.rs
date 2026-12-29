use super::*;
use crate::{AgentBehavior, AgentMotion, AgentUpdate};

mod agents;
mod bodies;

struct Idle;
impl AgentBehavior for Idle {
    fn update(&mut self, _: AgentUpdate<'_>) -> AgentMotion {
        unreachable!()
    }
}

fn split_activation() -> SimulationActivationConfig {
    let band = |r: f32| engine_core::ActivationBand::new(r, r + 2.);
    SimulationActivationConfig {
        physics: engine_physics::PhysicsActivationConfig {
            body: band(7.),
            query: band(14.),
        },
        animation: engine_uaf::UafActivationConfig {
            active: band(30.),
            reduced_rate_m: 15.,
        },
        mover: engine_mover::MoverActivationConfig { active: band(20.) },
        ai: band(10.),
        background_ai_m: 40.,
    }
}
