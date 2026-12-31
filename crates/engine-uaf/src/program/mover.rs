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
    #[serde(default = "crate::unit_f32")]
    rate: f32,
    #[serde(default)]
    mix: MotionMix,
    #[serde(default)]
    drive_facing: bool,
}
/// The clip name is resolved at compile time. Playback retains only its range and controls.
struct Player {
    frames: Range<usize>,
    rate: f32,
    mix: MotionMix,
    drive_facing: bool,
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
        let mut players = Vec::with_capacity(specs.len());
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
            players.push(Player {
                frames,
                rate: spec.rate,
                mix: spec.mix,
                drive_facing: spec.drive_facing,
            });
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

impl Sample {
    /// Freeze the matching cursor during lowering, even if every consumer
    /// of the resulting pose is masked out on this display.
    pub(super) fn matched(bank: &MotionBank, actor: &crate::UafInstance) -> Option<Self> {
        let a = actor.current_sample.min(bank.poses.len().checked_sub(1)?);
        Some(Self {
            a,
            b: bank.next_sample_in_clip(a),
            t: actor.sample_fraction.clamp(0., 1.),
            mirrored: actor.mirrored,
        })
    }

    #[inline]
    pub(super) fn from_clip_frame(
        start: usize,
        len: usize,
        looping: bool,
        frame: f64,
        mirrored: bool,
    ) -> Self {
        let last = len.saturating_sub(1);
        let a = (frame.floor() as usize).min(last);
        let b = if looping {
            (a + 1) % len.max(1)
        } else {
            (a + 1).min(last)
        };
        Self {
            a: start + a,
            b: start + b,
            t: frame.fract() as f32,
            mirrored,
        }
    }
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
    fn player_at(&self, action: MotionAction, frame: f64) -> Option<&Player> {
        if action.graph != self.id {
            return None;
        }
        let player = self.actions.players.get(action.index)?;
        (0.0..=player.last()).contains(&frame).then_some(player)
    }
    pub(super) fn motion_pose(&self, sample: MotionSample) -> Option<Sample> {
        let player = self.player_at(sample.playback.action, sample.frame)?;
        Some(player.sample(sample.frame, sample.playback.mirrored))
    }
}

impl MotionProgram for MotionBank {
    fn graph_id(&self) -> u64 {
        self.graph.evaluation().id
    }
    fn step(&self, step: &MotionStep) -> Option<MotionProposal> {
        if !step.dt.is_finite() || step.dt <= 0. {
            return None;
        }
        let player = self
            .graph
            .evaluation()
            .player_at(step.playback.action, step.frame)?;
        let next_frame = (step.frame
            + f64::from(step.dt) * f64::from(self.fps) * f64::from(player.rate))
        .min(player.last());
        let read = |frame: f64| {
            let Sample { a, b, t, .. } = player.sample(frame, false);
            let position = self.cumulative_root_xz[a].lerp(self.cumulative_root_xz[b], t);
            let yaw = self.poses[a].heading;
            (
                position,
                yaw + crate::wrap_yaw(self.poses[b].heading - yaw) * t,
            )
        };
        let (a, yaw_a) = read(step.frame);
        let (b, yaw_b) = read(next_frame);
        let travel = b - a;
        let sign = if step.playback.mirrored { -1. } else { 1. };
        let delta = RootMotionDelta {
            translation: step.orientation * Vec3::new(sign * travel.x, 0., travel.y),
            yaw_delta: if player.drive_facing {
                sign * crate::wrap_yaw(yaw_b - yaw_a)
            } else {
                0.
            },
        };
        Some(MotionProposal {
            delta,
            next_frame,
            finished: next_frame >= player.last(),
            mix: player.mix,
            preserve_vertical: true,
            drive_facing: player.drive_facing,
        })
    }
}
