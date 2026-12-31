//! Fixed-step contract between an animation program and a movement simulator.
//! All deltas crossing this boundary are world-space metres and yaw radians.
use super::RootMotionDelta;
use crate::EntityId;
use glam::{DVec3, Quat, Vec3};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionAction {
    pub graph: u64,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Playback {
    pub action: MotionAction,
    /// Stable for the duration of a request. Change it to replay the same action.
    pub serial: u64,
    pub mirrored: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionCommand {
    Play(Playback),
    Stop,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MotionMix {
    Additive,
    #[default]
    Override,
    Blend(f32),
}

#[derive(Clone, Copy, Debug)]
pub struct MotionStep {
    pub entity: EntityId,
    pub step_id: u64,
    pub dt: f32,
    pub playback: Playback,
    pub frame: f64,
    pub position: DVec3,
    pub orientation: Quat,
    pub velocity: Vec3,
    pub grounded: bool,
    pub proposed: RootMotionDelta,
    pub previous_accepted: RootMotionDelta,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionProposal {
    pub delta: RootMotionDelta,
    pub next_frame: f64,
    pub finished: bool,
    pub mix: MotionMix,
    pub preserve_vertical: bool,
    pub drive_facing: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionSample {
    pub step_id: u64,
    pub playback: Playback,
    pub frame: f64,
    pub finished: bool,
}

/// A program is shared, and the fixed-step cursor belongs to the actor.
/// Returning None cancels a stale or invalid request without moving the actor.
pub trait MotionProgram: Sync {
    fn graph_id(&self) -> u64;
    fn step(&self, input: &MotionStep) -> Option<MotionProposal>;
}
