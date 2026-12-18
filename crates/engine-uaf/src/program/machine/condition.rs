use super::super::{AnimState, Parameter, TraitUpdate, parameters::Layout};
use anyhow::{Result, ensure};
use serde::Deserialize;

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

#[derive(Deserialize, Default)]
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
    fn apply<T: PartialOrd>(&self, left: T, right: T) -> bool {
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
        })
    }
}

impl Condition<usize> {
    pub fn matches(&self, info: &TraitUpdate, elapsed: f32) -> bool {
        let p = &info.ctx.physics;
        match self {
            Self::All(cs) => cs.iter().all(|c| c.matches(info, elapsed)),
            Self::Any(cs) => cs.iter().any(|c| c.matches(info, elapsed)),
            Self::Not(c) => !c.matches(info, elapsed),
            Self::After(seconds) => elapsed >= *seconds,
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
        }
    }
}

impl Condition<String> {
    pub fn scope(&mut self, prefix: &str) {
        match self {
            Self::Finished(key) => *key = format!("{prefix}::{key}"),
            Self::All(list) | Self::Any(list) => list.iter_mut().for_each(|c| c.scope(prefix)),
            Self::Not(inner) => inner.scope(prefix),
            _ => {}
        }
    }
}
