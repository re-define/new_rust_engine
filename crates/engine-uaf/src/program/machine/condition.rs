use super::super::{
    AnimState, EvaluationGraph, Parameter, TraitUpdate, parameters::Layout, timeline,
};
use anyhow::{Result, ensure};
use serde::Deserialize;

/// Evaluation context for UE6 UAF StateTree and Chooser conditions.
pub(in crate::program) struct ConditionEval<'a, 'b> {
    pub info: &'a TraitUpdate<'a, 'b>,
    pub elapsed_s: f32,
    pub time_ignoring_reentry_s: f32,
    pub graph: &'a EvaluationGraph,
    pub clocks: &'a timeline::Clocks,
    pub active_sequence: Option<usize>,
    pub interaction_target_dist: Option<f32>,
    pub gameplay_tags: &'a std::collections::BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::program) enum Condition<K> {
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
    Signal(Signal),
    Motion(AnimState),
    After(f32),
    Event(K),
    Finished(K),
    Parameter {
        name: K,
        #[serde(default)]
        op: Compare,
        value: Parameter,
    },
    Test {
        source: Source,
        op: Compare,
        value: f32,
    },
    /// UE6 `FUAFStateTreeTimeInStateCondition`: checks `elapsed_s` or `time_ignoring_reentry_s`.
    TimeInState {
        #[serde(default = "default_ge")]
        op: Compare,
        value: f32,
        #[serde(default)]
        ignore_reentry: bool,
    },
    /// UE6 `FUAFTimeRemainingCondition`: checks remaining time (seconds or normalized ratio)
    /// on a named sequence or the active state's leaf sequence.
    TimeRemaining {
        #[serde(default)]
        sequence: Option<K>,
        #[serde(default = "default_le")]
        op: Compare,
        value: f32,
        #[serde(default)]
        ratio: bool,
    },
    /// UE6 `FUAFIsLoopingCondition`: checks whether a sequence (or the active state's sequence) loops.
    IsLooping {
        #[serde(default)]
        sequence: Option<K>,
        #[serde(default = "default_true")]
        expected: bool,
    },
    /// UE6 `FUAFInBranchWindowCondition`: true while a stateful notify window with `name` is open.
    InBranchWindow {
        name: String,
    },
    /// UE6 `FUAFAngleThresholdCondition`: unsigned angle (degrees) between actor forward (+Z)
    /// and local planar movement / predicted trajectory direction.
    AngleThreshold {
        #[serde(default = "default_ge")]
        op: Compare,
        degrees: f32,
    },
    /// UE6 `FUAFDistanceThresholdCondition`: distance (meters) to active interaction alignment
    /// target, first warp target, or trajectory horizon endpoint.
    DistanceThreshold {
        #[serde(default = "default_le")]
        op: Compare,
        distance: f32,
    },
    /// UE6 `FUAFStateAnimTaskIsValidCondition`: priming check verifying that a target
    /// Chooser or ProxyPlayer resolves a valid non-fallback entry.
    StateAnimTaskIsValid {
        target: String,
    },
}

fn default_ge() -> Compare {
    Compare::Ge
}
fn default_le() -> Compare {
    Compare::Le
}
fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::program) enum Signal {
    Grounded,
    Landed,
    Dashing,
    Sliding,
    Traversing,
    Airborne,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::program) enum Source {
    Speed,
    VerticalSpeed,
    Impact,
    Jumps,
    LandingSpeed,
}

#[derive(Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(in crate::program) enum Compare {
    #[default]
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
impl Compare {
    pub(in crate::program) fn apply<T: PartialOrd>(&self, left: T, right: T) -> bool {
        match self {
            Self::Eq => left == right,
            Self::Ne => left != right,
            Self::Lt => left < right,
            Self::Le => left <= right,
            Self::Gt => left > right,
            Self::Ge => left >= right,
        }
    }
}

impl Condition<String> {
    pub fn bind(self, layout: &mut Layout) -> Result<Condition<usize>> {
        use Condition as C;
        Ok(match self {
            Self::All(list) | Self::Any(list) if list.is_empty() => {
                anyhow::bail!("empty condition list")
            }
            Self::All(list) => C::All(
                list.into_iter()
                    .map(|c| c.bind(layout))
                    .collect::<Result<_>>()?,
            ),
            Self::Any(list) => C::Any(
                list.into_iter()
                    .map(|c| c.bind(layout))
                    .collect::<Result<_>>()?,
            ),
            Self::Not(c) => C::Not(Box::new(c.bind(layout)?)),
            Self::After(seconds) => {
                ensure!(seconds >= 0. && seconds.is_finite(), "invalid state delay");
                C::After(seconds)
            }
            Self::Finished(name) => C::Finished(layout.sequence(&name)?),
            Self::Event(name) => C::Event(layout.event(name)?),
            Self::Parameter { name, op, value } => {
                ensure!(
                    matches!(op, Compare::Eq | Compare::Ne) || matches!(value, Parameter::Float(_)),
                    "ordered comparison requires a float"
                );
                C::Parameter {
                    name: layout.parameter(&name, value)?,
                    op,
                    value,
                }
            }
            Self::Signal(s) => C::Signal(s),
            Self::Motion(m) => C::Motion(m),
            Self::Test { source, op, value } => {
                ensure!(value.is_finite(), "nonfinite condition");
                C::Test { source, op, value }
            }
            Self::TimeInState {
                op,
                value,
                ignore_reentry,
            } => {
                ensure!(value.is_finite() && value >= 0.0, "invalid time_in_state");
                C::TimeInState {
                    op,
                    value,
                    ignore_reentry,
                }
            }
            Self::TimeRemaining {
                sequence,
                op,
                value,
                ratio,
            } => {
                ensure!(value.is_finite() && value >= 0.0, "invalid time_remaining");
                let sequence = sequence.map(|name| layout.sequence(&name)).transpose()?;
                C::TimeRemaining {
                    sequence,
                    op,
                    value,
                    ratio,
                }
            }
            Self::IsLooping { sequence, expected } => {
                let sequence = sequence.map(|name| layout.sequence(&name)).transpose()?;
                C::IsLooping { sequence, expected }
            }
            Self::InBranchWindow { name } => {
                ensure!(!name.trim().is_empty(), "empty branch window name");
                C::InBranchWindow { name }
            }
            Self::AngleThreshold { op, degrees } => {
                ensure!(
                    degrees.is_finite() && (0.0..=180.0).contains(&degrees),
                    "invalid angle_threshold degrees"
                );
                C::AngleThreshold { op, degrees }
            }
            Self::DistanceThreshold { op, distance } => {
                ensure!(
                    distance.is_finite() && distance >= 0.0,
                    "invalid distance_threshold"
                );
                C::DistanceThreshold { op, distance }
            }
            Self::StateAnimTaskIsValid { target } => {
                ensure!(!target.trim().is_empty(), "empty state_anim_task target");
                C::StateAnimTaskIsValid { target }
            }
        })
    }
}

impl Condition<usize> {
    pub fn matches(&self, eval: &ConditionEval<'_, '_>) -> bool {
        let info = eval.info;
        let p = &info.ctx.physics;
        match self {
            Self::All(cs) => cs.iter().all(|c| c.matches(eval)),
            Self::Any(cs) => cs.iter().any(|c| c.matches(eval)),
            Self::Not(c) => !c.matches(eval),
            Self::After(seconds) => eval.elapsed_s >= *seconds,
            Self::Finished(id) => info.inputs.finished[*id],
            Self::Event(id) => info.inputs.events[*id],
            Self::Parameter { name, op, value } => match (info.inputs.values[*name], value) {
                (Parameter::Bool(a), Parameter::Bool(b)) => op.apply(a, *b),
                (Parameter::Float(a), Parameter::Float(b)) => op.apply(a, *b),
                _ => unreachable!("validated parameter types"),
            },
            Self::Signal(s) => match s {
                Signal::Grounded => p.grounded,
                Signal::Airborne => !p.grounded,
                Signal::Landed => p.landed,
                Signal::Sliding => p.slide_phase.is_some(),
                Signal::Dashing => p.dashing,
                Signal::Traversing => p.traversal.is_some(),
            },
            Self::Motion(m) => info.motion == *m,
            Self::Test { source, op, value } => op.apply(
                match source {
                    Source::Speed => p.velocity.x.hypot(p.velocity.z),
                    Source::VerticalSpeed => p.velocity.y,
                    Source::Impact => p.impact_impulse,
                    Source::Jumps => p.jumps as f32,
                    Source::LandingSpeed => p.landing_speed,
                },
                *value,
            ),
            Self::TimeInState {
                op,
                value,
                ignore_reentry,
            } => {
                let t = if *ignore_reentry {
                    eval.time_ignoring_reentry_s
                } else {
                    eval.elapsed_s
                };
                op.apply(t, *value)
            }
            Self::TimeRemaining {
                sequence,
                op,
                value,
                ratio,
            } => {
                let Some(seq_id) = sequence.or(eval.active_sequence) else {
                    return false;
                };
                let (Some(seq), Some(st)) = (
                    eval.graph.sequences.get(seq_id),
                    eval.clocks.states.get(seq_id),
                ) else {
                    return false;
                };
                if !st.active && !st.finished {
                    return false;
                }
                let rem_ratio = if st.finished {
                    0.0f32
                } else {
                    (1.0 - st.phase as f32).clamp(0.0, 1.0)
                };
                let measured = if *ratio {
                    rem_ratio
                } else {
                    let span = if seq.looping {
                        seq.len as f32
                    } else {
                        seq.len.saturating_sub(1) as f32
                    };
                    let fps = info.ctx.bank.fps.max(1.0);
                    let rate = seq.rate.max(1e-4);
                    rem_ratio * span / (fps * rate)
                };
                op.apply(measured, *value)
            }
            Self::IsLooping { sequence, expected } => {
                let Some(seq_id) = sequence.or(eval.active_sequence) else {
                    return false;
                };
                eval.graph
                    .sequences
                    .get(seq_id)
                    .is_some_and(|s| s.looping == *expected)
            }
            Self::InBranchWindow { name } => eval.clocks.has_open_window(name),
            Self::AngleThreshold { op, degrees } => {
                let local_vel = info.ctx.world_rot.conjugate() * p.velocity;
                let (dx, dz) = if local_vel.x.hypot(local_vel.z) > 0.05 {
                    (local_vel.x, local_vel.z)
                } else {
                    let pt = info.ctx.trajectory.points[0].local_offset;
                    (pt.x, pt.z)
                };
                let angle_deg = if dx.hypot(dz) > 1e-4 {
                    dx.abs().atan2(dz).to_degrees()
                } else {
                    0.0
                };
                op.apply(angle_deg, *degrees)
            }
            Self::DistanceThreshold { op, distance } => {
                let measured = if let Some(d) = eval.interaction_target_dist {
                    d
                } else if let Some(warp) = info.ctx.warp_targets.first() {
                    info.ctx.world_pos.distance(warp.world_pos) as f32
                } else {
                    info.ctx.trajectory.points[2].local_offset.length()
                };
                op.apply(measured, *distance)
            }
            Self::StateAnimTaskIsValid { target } => eval.graph.branch_primed_valid(target, eval),
        }
    }
}

impl Condition<String> {
    pub fn scope(&mut self, prefix: &str) {
        match self {
            Self::Finished(key) => *key = format!("{prefix}::{key}"),
            Self::TimeRemaining {
                sequence: Some(key),
                ..
            }
            | Self::IsLooping {
                sequence: Some(key),
                ..
            } => *key = format!("{prefix}::{key}"),
            Self::StateAnimTaskIsValid { target } => *target = format!("{prefix}::{target}"),
            Self::All(list) | Self::Any(list) => list.iter_mut().for_each(|c| c.scope(prefix)),
            Self::Not(inner) => inner.scope(prefix),
            _ => {}
        }
    }
}
