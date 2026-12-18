//! Blend time is independent of the spatial mask. Time scales dilate a
//! joint's ramp without changing the pose it eventually reaches.
use super::BlendMethod;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BlendCurve {
    Linear,
    #[default]
    Smooth,
    Smoother,
    EaseIn,
    EaseOut,
    Sine,
}

impl BlendCurve {
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0., 1.);
        match self {
            Self::Linear => t,
            Self::Smooth => t * t * (3. - 2. * t),
            Self::Smoother => (t * t * t * (t * (t * 6. - 15.) + 10.)).clamp(0., 1.),
            Self::EaseIn => t * t,
            Self::EaseOut => t * (2. - t),
            Self::Sine => 0.5 - 0.5 * (std::f32::consts::PI * t).cos(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(super) struct Spec {
    method: BlendMethod,
    mode: crate::BlendProfileType,
    curve: BlendCurve,
    hip: f32,
    bones: BTreeMap<String, f32>,
    sets: BTreeMap<String, f32>,
}
impl Default for Spec {
    fn default() -> Self {
        Self {
            method: BlendMethod::Live,
            mode: crate::BlendProfileType::TimeFactor,
            curve: BlendCurve::Linear,
            hip: 1.,
            bones: BTreeMap::new(),
            sets: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Profile {
    pub method: BlendMethod,
    pub mode: crate::BlendProfileType,
    pub curve: BlendCurve,
    pub hip: f32,
    scales: Box<[f32]>,
    pub longest: f32,
}

impl Profile {
    pub fn uniform_with_curve(method: BlendMethod, curve: BlendCurve) -> Self {
        Self {
            method,
            mode: crate::BlendProfileType::TimeFactor,
            curve,
            hip: 1.0,
            scales: Box::new([]),
            longest: 1.0,
        }
    }
}
impl Spec {
    pub fn compile(
        self,
        bones: &[String],
        abstract_skeleton: Option<&crate::DefaultAbstractSkeleton>,
        schema: Option<&crate::AttributeSchema>,
    ) -> Result<Profile> {
        ensure!(
            std::iter::once(&self.hip)
                .chain(self.bones.values())
                .chain(self.sets.values())
                .all(|&x| x.is_finite() && x > 0.),
            "expected positive blend profile factors"
        );
        let mut longest = match self.mode {
            crate::BlendProfileType::TimeFactor => self.hip.max(1.),
            crate::BlendProfileType::WeightFactor => (1.0 / self.hip).max(1.),
        };
        let mut scales = if self.bones.is_empty() && self.sets.is_empty() {
            Vec::new()
        } else {
            vec![1.; bones.len()]
        };
        if !self.sets.is_empty() {
            let abs =
                abstract_skeleton.context("abstract skeleton required for blend profile sets")?;
            let schema = schema.context("attribute schema required for blend profile sets")?;
            for (set_name, &factor) in &self.sets {
                let set_guid = abs
                    .set_collection
                    .find_set_guid(set_name)
                    .with_context(|| format!("unknown blend profile set '{set_name}'"))?;
                if let Some(named_set) = schema.find_named_set_by_guid(set_guid, 0)
                    && let Some(bone_set) = named_set.bone_set()
                {
                    for j in 0..bone_set.len() {
                        if let Some(bind) =
                            bone_set.get_binding_index(crate::AttributeSetIndex(j as u16))
                            && let Some(slot) = scales.get_mut(bind.as_usize())
                        {
                            *slot = factor;
                            longest = match self.mode {
                                crate::BlendProfileType::TimeFactor => longest.max(factor),
                                crate::BlendProfileType::WeightFactor => longest.max(1.0 / factor),
                            };
                        }
                    }
                }
            }
        }
        for (name, factor) in self.bones {
            let i = abstract_skeleton
                .and_then(|abs| abs.label_binding.resolve_bone_index(&name, bones))
                .or_else(|| bones.iter().position(|b| b == &name))
                .with_context(|| format!("unknown blend profile bone or label '{name}'"))?;
            scales[i] = factor;
            longest = match self.mode {
                crate::BlendProfileType::TimeFactor => longest.max(factor),
                crate::BlendProfileType::WeightFactor => longest.max(1.0 / factor),
            };
        }
        Ok(Profile {
            method: self.method,
            mode: self.mode,
            curve: self.curve,
            hip: self.hip,
            scales: scales.into_boxed_slice(),
            longest,
        })
    }
}

/// Time measured in units of the unscaled blend duration. Keeping both
/// ramps preserves the exact per-joint pose when a fade-in is stopped early.
#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Ramp {
    pub enter: f32,
    pub leave: f32,
}
impl Profile {
    pub fn alpha(&self, time: Ramp, factor: f32) -> f32 {
        match self.mode {
            crate::BlendProfileType::TimeFactor => {
                self.curve.sample(time.enter / factor)
                    * (1. - self.curve.sample(time.leave / factor))
            }
            crate::BlendProfileType::WeightFactor => {
                let enter = (self.curve.sample(time.enter) * factor).clamp(0., 1.);
                let leave = (self.curve.sample(time.leave) * factor).clamp(0., 1.);
                enter * (1. - leave)
            }
        }
    }
    pub fn joint(&self, time: Ramp, bone: usize) -> f32 {
        self.alpha(time, self.scale(bone))
    }
    pub fn channel(&self, time: Ramp, bone: Option<usize>) -> f32 {
        self.alpha(time, bone.map_or(1., |i| self.scale(i)))
    }
    pub fn scale(&self, bone: usize) -> f32 {
        self.scales.get(bone).copied().unwrap_or(1.)
    }
    pub fn hip(&self, time: Ramp) -> f32 {
        self.alpha(time, self.hip)
    }
    pub fn uniform(&self) -> bool {
        self.scales.is_empty() && self.hip == 1.
    }
}
