//! A fixed-step animation player samples root travel without evaluating the
//! display pose. The Mover returns the accepted movement and display cursor.
use super::EvaluationGraph;
use crate::MotionBank;
use anyhow::{Context, Result, ensure};
use engine_core::motion::{
    MotionAction, MotionMix, MotionProgram, MotionProposal, MotionSample, MotionStep,
    RootMotionDelta,
};
use glam::Vec3;
use serde::Deserialize;
use std::{collections::BTreeMap, ops::Range};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    clip: String,
    #[serde(default = "unit")]
    rate: f32,
    #[serde(default)]
    mix: MotionMix,
    #[serde(default)]
    drive_facing: bool,
}
fn unit() -> f32 {
    1.
}

struct Player {
    frames: Range<usize>,
    spec: Spec,
}
pub(super) struct Actions {
    keys: BTreeMap<String, usize>,
    players: Vec<Player>,
}
impl Actions {
    pub fn compile(
        specs: BTreeMap<String, Spec>,
        clips: &[(Range<usize>, String)],
    ) -> Result<Self> {
        let mut keys = BTreeMap::new();
        let mut players = Vec::new();
        for (key, spec) in specs {
            ensure!(
                !key.trim().is_empty()
                    && spec.rate.is_finite()
                    && spec.rate > 0.
                    && spec.rate <= 1024.,
                "bad mover action '{key}'"
            );
            ensure!(
                !matches!(spec.mix, MotionMix::Blend(w) if !(0.0..=1.0).contains(&w)),
                "bad movement blend weight"
            );
            let frames = clips
                .iter()
                .find(|(r, name)| *name == spec.clip && r.len() > 1)
                .with_context(|| {
                    format!("mover action {key} needs a clip with at least two samples")
                })?
                .0
                .clone();
            keys.insert(key, players.len());
            players.push(Player { frames, spec });
        }
        Ok(Self { keys, players })
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Sample {
    pub a: usize,
    pub b: usize,
    pub t: f32,
    pub mirrored: bool,
}
impl Player {
    fn sample(&self, time: f64, mirrored: bool) -> Sample {
        let a = self.frames.start + time.floor() as usize;
        Sample {
            a,
            b: (a + 1).min(self.frames.end - 1),
            t: time.fract() as f32,
            mirrored,
        }
    }
    fn last(&self) -> f64 {
        (self.frames.len() - 1) as f64
    }
}

impl EvaluationGraph {
    pub fn motion_action(&self, name: &str) -> Option<MotionAction> {
        Some(MotionAction {
            graph: self.id,
            index: *self.actions.keys.get(name)?,
        })
    }
    pub(super) fn motion_pose(&self, sample: MotionSample) -> Option<Sample> {
        if sample.playback.action.graph != self.id {
            return None;
        }
        let player = self.actions.players.get(sample.playback.action.index)?;
        (0.0..=player.last())
            .contains(&sample.frame)
            .then(|| player.sample(sample.frame, sample.playback.mirrored))
    }
}

fn shortest(angle: f32) -> f32 {
    angle.sin().atan2(angle.cos())
}
impl MotionProgram for MotionBank {
    fn graph_id(&self) -> u64 {
        self.graph.evaluation().id
    }
    fn step(&self, step: &MotionStep) -> Option<MotionProposal> {
        if step.playback.action.graph != self.graph_id() || !step.dt.is_finite() || step.dt <= 0. {
            return None;
        }
        let player = self
            .graph
            .evaluation()
            .actions
            .players
            .get(step.playback.action.index)?;
        if !(0.0..=player.last()).contains(&step.frame) {
            return None;
        }
        let next_frame = (step.frame
            + f64::from(step.dt) * f64::from(self.fps) * f64::from(player.spec.rate))
        .min(player.last());
        let read = |frame: f64| {
            let Sample { a, b, t, .. } = player.sample(frame, false);
            let position = self.cumulative_root_xz[a].lerp(self.cumulative_root_xz[b], t);
            let yaw = self.poses[a].heading;
            (position, yaw + shortest(self.poses[b].heading - yaw) * t)
        };
        let (a, yaw_a) = read(step.frame);
        let (b, yaw_b) = read(next_frame);
        let travel = b - a;
        let sign = if step.playback.mirrored { -1. } else { 1. };
        let delta = RootMotionDelta {
            translation: step.orientation * Vec3::new(sign * travel.x, 0., travel.y),
            yaw_delta: if player.spec.drive_facing {
                sign * shortest(yaw_b - yaw_a)
            } else {
                0.
            },
        };
        Some(MotionProposal {
            delta,
            next_frame,
            finished: next_frame >= player.last(),
            mix: player.spec.mix,
            preserve_vertical: true,
            drive_facing: player.spec.drive_facing,
        })
    }
}
