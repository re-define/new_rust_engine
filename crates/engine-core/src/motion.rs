//! Data exchanged by character movement and animation. Movement owns collision
//! and accepts a path. Animation can choose and sample it without a physics world.
mod program;
use crate::EntityId;
use glam::{DVec3, Vec3};
pub use program::{
    MotionAction, MotionCommand, MotionMix, MotionProgram, MotionProposal, MotionSample,
    MotionStep, Playback,
};
use serde::{Deserialize, Serialize};

/// Animation root displacement, in metres and radians.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct RootMotionDelta {
    pub translation: Vec3,
    pub yaw_delta: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TrajectoryPoint {
    pub time_offset_s: f32,
    pub local_offset: Vec3,
    pub facing_dir: Vec3,
}

/// Future trajectory in character-local space for motion matching.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrajectoryPrediction {
    pub points: [TrajectoryPoint; 3],
    pub desired_speed: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraversalKind {
    Vault,
    Mantle,
}

/// All distances are metres along the approach direction. Contacts are relative
/// to start, in world axes (right palm, left palm, right sole, left sole).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TraversalProbe {
    pub kind: TraversalKind,
    pub start: DVec3,
    pub forward: Vec3,
    pub start_yaw: f32,
    pub entry_speed: f32,
    pub radius: f32,
    pub face: f32,
    pub height: f32,
    /// Contiguous top depth, capped at the probe horizon.
    pub thickness: f32,
    pub support: DVec3,
    pub obstacle: EntityId,
    pub end: DVec3,
    pub landing: EntityId,
    pub contacts: [Vec3; 4],
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TraversalPath {
    pub probe: TraversalProbe,
    pub clip_id: u64,
    pub duration_s: f32,
}

/// Read-only animation data, shared by all controllers on the rig. The sample
/// is cumulative from the start, so a fixed tick can cut across warp windows.
pub trait TraversalMotion: Sync {
    fn choose(
        &self,
        probe: &TraversalProbe,
        admissible: &mut dyn FnMut(&TraversalPath) -> bool,
    ) -> Option<TraversalPath>;
    fn sample(&self, path: &TraversalPath, phase: f32) -> Option<RootMotionDelta>;
}
