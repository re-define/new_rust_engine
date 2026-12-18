//! Decode the authored bank and a live character through the same channel
//! layout. All trajectory samples are in actor-local XZ, in metres/seconds.
use super::*;
use crate::MotionPose;
use engine_core::motion::TrajectoryPrediction;
use glam::{Quat, Vec3};
use std::collections::BTreeMap;
use std::f32::consts::TAU;

/// Queries use fixed-size stack storage. The cost of an indexed row is its
/// actual channel count; the matrix has no per-row padding or heap objects.
pub(super) const MAX_DIMS: usize = 256;
const TIMES: [f32; 3] = [0.2, 0.4, 0.6];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Channel {
    feature: Feature,
    weight: f32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Left,
    Right,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Axes {
    X,
    Y,
    Z,
    Xy,
    Xz,
    Yz,
    Xyz,
}
impl Axes {
    fn indices(self) -> &'static [usize] {
        match self {
            Self::X => &[0],
            Self::Y => &[1],
            Self::Z => &[2],
            Self::Xy => &[0, 1],
            Self::Xz => &[0, 2],
            Self::Yz => &[1, 2],
            Self::Xyz => &[0, 1, 2],
        }
    }
    fn write(self, value: Vec3, output: &mut [f32]) {
        for (&axis, x) in self.indices().iter().zip(output) {
            *x = value[axis];
        }
    }
}
fn xz() -> Axes {
    Axes::Xz
}
fn xyz() -> Axes {
    Axes::Xyz
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Feature {
    TrajectoryPosition {
        time_s: f32,
        #[serde(default = "xz")]
        axes: Axes,
    },
    TrajectoryHeading {
        time_s: f32,
        #[serde(default = "xz")]
        axes: Axes,
    },
    TrajectoryVelocity {
        time_s: f32,
        #[serde(default = "xz")]
        axes: Axes,
    },
    FootPosition {
        side: Side,
        #[serde(default = "xyz")]
        axes: Axes,
    },
    FootVelocity {
        side: Side,
        #[serde(default = "xyz")]
        axes: Axes,
    },
    Hip {
        #[serde(default = "xyz")]
        axes: Axes,
    },
    BoneRotation {
        bone: String,
    },
    /// Hip-relative bone position along the skeleton kinematic chain
    /// (resolved via `AbstractSkeletonLabelBinding` or concrete bone name).
    BonePosition {
        bone: String,
        #[serde(default = "xyz")]
        axes: Axes,
    },
    /// UE6 `UPoseSearchFeatureChannel_FloatFromVar`: matches a live actor/module
    /// float variable against per-clip authored values.
    VariableFloat {
        name: String,
        #[serde(default)]
        default: f32,
        #[serde(default)]
        clip_values: BTreeMap<String, f32>,
    },
    /// UE6 `UPoseSearchFeatureChannel_BoolFromVar`: matches a live actor/module
    /// boolean variable (encoded as `0.0` / `1.0`) against per-clip authored values.
    VariableBool {
        name: String,
        #[serde(default)]
        default: bool,
        #[serde(default)]
        clip_values: BTreeMap<String, bool>,
    },
    Phase,
    Speed,
}
struct Bound {
    source: Feature,
    range: Range<usize>,
    joint: usize,
    weight: f32,
}

#[derive(Clone, Copy)]
struct Waypoint {
    t: f32,
    pos: Vec3,
    heading: Vec3,
}
impl Waypoint {
    const START: Self = Self {
        t: 0.,
        pos: Vec3::ZERO,
        heading: Vec3::Z,
    };
}
struct Frame<'a> {
    path: [Waypoint; 4],
    feet: [f32; 12],
    hip: Vec3,
    rotations: &'a [Quat],
    mirrored: bool,
    phase: f32,
    speed: f32,
    clip_name: Option<&'a str>,
    actor: Option<&'a UafInstance>,
}
impl<'a> Frame<'a> {
    fn sample(pose: &'a MotionPose, phase: f32, clip_name: Option<&'a str>) -> Self {
        let mut path = [Waypoint::START; 4];
        for ((p, f), t) in path[1..]
            .iter_mut()
            .zip(pose.features.chunks_exact(4))
            .zip(TIMES)
        {
            *p = Waypoint {
                t,
                pos: Vec3::new(f[0], 0., f[1]),
                heading: Vec3::new(f[2], 0., f[3]).normalize_or(Vec3::Z),
            };
        }
        Self {
            path,
            feet: pose.feet,
            hip: pose.hip,
            rotations: &pose.rotations,
            mirrored: false,
            phase,
            speed: pose.ground_velocity.length(),
            clip_name,
            actor: None,
        }
    }
    fn predict(&mut self, prediction: &TrajectoryPrediction, mirror: bool) -> Option<()> {
        let flip = if mirror { -1. } else { 1. };
        let implicit = prediction.points.iter().all(|p| p.time_offset_s == 0.);
        let mut prev = Waypoint::START;
        for ((dst, p), fallback) in self.path[1..].iter_mut().zip(prediction.points).zip(TIMES) {
            let t = if implicit { fallback } else { p.time_offset_s };
            if !t.is_finite()
                || t <= prev.t
                || !p.local_offset.is_finite()
                || !p.facing_dir.is_finite()
            {
                return None;
            }
            *dst = Waypoint {
                t,
                pos: Vec3::new(p.local_offset.x * flip, 0., p.local_offset.z),
                heading: Vec3::new(p.facing_dir.x * flip, 0., p.facing_dir.z)
                    .normalize_or(prev.heading),
            };
            prev = *dst;
        }
        self.speed = prediction.desired_speed;
        Some(())
    }
    fn trajectory(&self, t: f32) -> (Vec3, Vec3, Vec3) {
        let i = if t <= self.path[1].t {
            0
        } else if t <= self.path[2].t {
            1
        } else {
            2
        };
        let a = self.path[i];
        let b = self.path[i + 1];
        let u = ((t - a.t) / (b.t - a.t)).clamp(0., 1.);
        (
            a.pos.lerp(b.pos, u),
            a.heading.lerp(b.heading, u).normalize_or(b.heading),
            (b.pos - a.pos) / (b.t - a.t),
        )
    }
}

impl Bound {
    fn write(&self, frame: &Frame, bank: &MotionBank, row: &mut [f32]) {
        use Feature::*;
        let out = &mut row[self.range.clone()];
        match &self.source {
            TrajectoryPosition { time_s, axes } => axes.write(frame.trajectory(*time_s).0, out),
            TrajectoryHeading { time_s, axes } => axes.write(frame.trajectory(*time_s).1, out),
            TrajectoryVelocity { time_s, axes } => axes.write(frame.trajectory(*time_s).2, out),
            FootPosition { side, axes } | FootVelocity { side, axes } => {
                let i = if matches!(self.source, FootVelocity { .. }) {
                    6
                } else {
                    0
                } + 3 * (*side as usize);
                axes.write(Vec3::from_slice(&frame.feet[i..]), out);
            }
            Hip { axes } => axes.write(frame.hip, out),
            BoneRotation { .. } => {
                let q = sample_bone_rot(frame, bank, self.joint);
                // Two basis vectors have no antipodal sign discontinuity.
                out[..3].copy_from_slice(&(q * Vec3::X).to_array());
                out[3..].copy_from_slice(&(q * Vec3::Y).to_array());
            }
            BonePosition { axes, .. } => {
                let pos = bone_chain_position(frame, bank, self.joint);
                axes.write(pos, out);
            }
            VariableFloat {
                name,
                default,
                clip_values,
            } => {
                let val = if let Some(actor) = frame.actor {
                    actor.pose_search_float_var(name).unwrap_or(*default)
                } else if let Some(clip) = frame.clip_name {
                    clip_values.get(clip).copied().unwrap_or(*default)
                } else {
                    *default
                };
                out[0] = val;
            }
            VariableBool {
                name,
                default,
                clip_values,
            } => {
                let flag = if let Some(actor) = frame.actor {
                    actor.pose_search_bool_var(name).unwrap_or(*default)
                } else if let Some(clip) = frame.clip_name {
                    clip_values.get(clip).copied().unwrap_or(*default)
                } else {
                    *default
                };
                out[0] = if flag { 1.0 } else { 0.0 };
            }
            Phase => {
                (out[0], out[1]) = (TAU * frame.phase).sin_cos();
            }
            Speed => out[0] = frame.speed,
        }
    }
}

pub(super) struct Schema {
    channels: Vec<Bound>,
    gain: Vec<f32>,
    pub feet: bool,
}

impl Schema {
    pub fn compile(
        channels: Vec<Channel>,
        normalize: bool,
        bank: &MotionBank,
    ) -> Result<(Self, Vec<f32>)> {
        use Feature::*;
        ensure!(
            !channels.is_empty() && !bank.poses.is_empty(),
            "no features or poses to index"
        );
        let mut feet = false;
        let mut size = 0;
        let mut bound = Vec::with_capacity(channels.len());
        for ch in channels {
            ensure!(
                ch.weight.is_finite() && ch.weight > 0.,
                "expected positive channel weight"
            );
            let mut joint = 0;
            let count = match &ch.feature {
                TrajectoryPosition { time_s, axes }
                | TrajectoryHeading { time_s, axes }
                | TrajectoryVelocity { time_s, axes } => {
                    ensure!(
                        (0.0..=TIMES[2]).contains(time_s) && !axes.indices().contains(&1),
                        "invalid trajectory horizon or vertical axis"
                    );
                    axes.indices().len()
                }
                FootPosition { axes, .. } | FootVelocity { axes, .. } => {
                    feet = true;
                    axes.indices().len()
                }
                Hip { axes } => axes.indices().len(),
                BoneRotation { bone } => {
                    joint = bank
                        .abstract_skeleton
                        .label_binding
                        .resolve_bone_index(bone, &bank.bone_names)
                        .or_else(|| bank.bone_names.iter().position(|name| name == bone))
                        .with_context(|| format!("unknown pose search bone or label '{bone}'"))?;
                    6
                }
                BonePosition { bone, axes } => {
                    joint = bank
                        .abstract_skeleton
                        .label_binding
                        .resolve_bone_index(bone, &bank.bone_names)
                        .or_else(|| bank.bone_names.iter().position(|name| name == bone))
                        .with_context(|| format!("unknown pose search bone or label '{bone}'"))?;
                    axes.indices().len()
                }
                VariableFloat {
                    name,
                    default,
                    clip_values,
                } => {
                    ensure!(
                        !name.trim().is_empty()
                            && default.is_finite()
                            && clip_values.values().all(|v| v.is_finite()),
                        "invalid variable_float channel '{name}'"
                    );
                    1
                }
                VariableBool { name, .. } => {
                    ensure!(
                        !name.trim().is_empty(),
                        "invalid variable_bool channel '{name}'"
                    );
                    1
                }
                Phase => 2,
                Speed => 1,
            };
            ensure!(
                size + count <= MAX_DIMS,
                "pose search exceeds {MAX_DIMS} dimensions"
            );
            bound.push(Bound {
                source: ch.feature,
                range: size..size + count,
                joint,
                weight: ch.weight,
            });
            size += count;
        }
        let mut matrix = vec![
            0.;
            bank.poses
                .len()
                .checked_mul(size)
                .context("pose matrix size")?
        ];
        for (i, row) in matrix.chunks_exact_mut(size).enumerate() {
            let clip_name = bank
                .clips
                .get(bank.clip_by_sample[i])
                .map(|(_, name)| name.as_str());
            let frame = Frame::sample(&bank.poses[i], phase(bank, i, 0.), clip_name);
            for ch in &bound {
                ch.write(&frame, bank, row);
            }
        }
        ensure!(
            matrix.iter().all(|v| v.is_finite()),
            "invalid pose features"
        );
        // Shared channel variance keeps the three axes of one vector in the
        // same coordinate system and lets databases compare costs directly.
        let mut gain = vec![0.; size];
        let mut variance = vec![0.; size];
        if normalize {
            let mut mean = vec![0.; size];
            for (i, row) in matrix.chunks_exact(size).enumerate() {
                for (j, &x) in row.iter().enumerate() {
                    let d = x as f64 - mean[j];
                    mean[j] += d / (i + 1) as f64;
                    variance[j] += d * (x as f64 - mean[j]);
                }
            }
        }
        for ch in &bound {
            let dims = ch.range.len() as f64;
            let var =
                variance[ch.range.clone()].iter().sum::<f64>() / (bank.poses.len() as f64 * dims);
            let scale = if var > 1e-8 { var } else { 1. };
            gain[ch.range.clone()].fill(((ch.weight as f64 / (dims * scale)).sqrt()) as f32);
        }
        for row in matrix.chunks_exact_mut(size) {
            for (x, w) in row.iter_mut().zip(&gain) {
                *x *= w;
            }
        }
        ensure!(
            matrix.iter().all(|v| v.is_finite()),
            "pose normalization overflow"
        );
        Ok((
            Self {
                channels: bound,
                gain,
                feet,
            },
            matrix,
        ))
    }

    pub fn width(&self) -> usize {
        self.gain.len()
    }

    pub fn query(&self, bank: &MotionBank, q: &PoseQuery, output: &mut [f32]) -> Option<()> {
        let actor = q.actor;
        let i = actor.current_sample;
        let clip_name = bank
            .clips
            .get(*bank.clip_by_sample.get(i)?)
            .map(|(_, name)| name.as_str());
        let mut frame = Frame::sample(
            bank.poses.get(i)?,
            phase(bank, i, actor.sample_fraction),
            clip_name,
        );
        frame.actor = Some(actor);
        frame.predict(q.trajectory, actor.mirrored)?;
        if self.feet
            && let Some(feet) = actor.history.foot_features(actor.mirrored)
        {
            frame.feet = feet;
        }
        if actor.last_evaluation.revision != 0 {
            if actor.current_pose.rotations.len() != bank.bone_names.len() {
                return None;
            }
            frame.hip = actor.current_pose.hip;
            if actor.mirrored {
                frame.hip.x = -frame.hip.x;
            }
            frame.rotations = &actor.current_pose.rotations;
            frame.mirrored = actor.mirrored;
        }
        for ch in &self.channels {
            ch.write(&frame, bank, output);
        }
        for (x, w) in output.iter_mut().zip(&self.gain) {
            *x *= w;
        }
        output.iter().all(|v| v.is_finite()).then_some(())
    }
    pub fn costs(&self, query: &[f32], row: &[f32]) -> Vec<f32> {
        self.channels
            .iter()
            .map(|c| distance(&query[c.range.clone()], &row[c.range.clone()]) as f32)
            .collect()
    }
}
fn phase(bank: &MotionBank, sample: usize, fraction: f32) -> f32 {
    let range = &bank.clips[bank.clip_by_sample[sample]].0;
    ((sample - range.start) as f32 + fraction) / range.len() as f32
}

#[inline]
fn sample_bone_rot(frame: &Frame, bank: &MotionBank, joint: usize) -> Quat {
    if frame.mirrored {
        let paired = bank
            .mirror_table
            .paired_bone
            .get(joint)
            .copied()
            .unwrap_or(joint);
        let q = frame
            .rotations
            .get(paired)
            .copied()
            .unwrap_or(Quat::IDENTITY);
        Quat::from_xyzw(q.x, -q.y, -q.z, q.w)
    } else {
        frame
            .rotations
            .get(joint)
            .copied()
            .unwrap_or(Quat::IDENTITY)
    }
}

/// Deterministic hip-relative bone position accumulated along the bone parent chain.
fn bone_chain_position(frame: &Frame, bank: &MotionBank, joint: usize) -> Vec3 {
    const SEGMENT_LEN: f32 = 0.25;
    let Some(parents) = bank.bone_parents.as_deref() else {
        return sample_bone_rot(frame, bank, joint) * (Vec3::Y * SEGMENT_LEN);
    };
    let mut chain = [0usize; 32];
    let mut len = 0usize;
    let mut cur = Some(joint);
    while let Some(idx) = cur {
        if len >= chain.len() || idx >= parents.len() {
            break;
        }
        chain[len] = idx;
        len += 1;
        cur = parents[idx].map(usize::from);
    }
    let mut world_rot = Quat::IDENTITY;
    let mut pos = Vec3::ZERO;
    for &idx in chain[..len].iter().rev() {
        world_rot = (world_rot * sample_bone_rot(frame, bank, idx)).normalize();
        pos += world_rot * (Vec3::Y * SEGMENT_LEN);
    }
    pos
}
