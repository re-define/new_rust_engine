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
    curve: BlendCurve,
    hip: f32,
    bones: BTreeMap<String, f32>,
}
impl Default for Spec {
    fn default() -> Self {
        Self {
            method: BlendMethod::Live,
            curve: BlendCurve::Linear,
            hip: 1.,
            bones: BTreeMap::new(),
        }
    }
}

pub(super) struct Profile {
    pub method: BlendMethod,
    pub curve: BlendCurve,
    pub hip: f32,
    scales: Box<[f32]>,
    pub longest: f32,
}
impl Spec {
    pub fn compile(self, bones: &[String]) -> Result<Profile> {
        ensure!(
            std::iter::once(&self.hip)
                .chain(self.bones.values())
                .all(|&x| x.is_finite() && x > 0.),
            "expected positive blend time scales"
        );
        let mut longest = self.hip.max(1.);
        let mut scales = if self.bones.is_empty() {
            Vec::new()
        } else {
            vec![1.; bones.len()]
        };
        for (name, scale) in self.bones {
            let i = bones
                .iter()
                .position(|b| b == &name)
                .with_context(|| format!("unknown blend profile bone '{name}'"))?;
            scales[i] = scale;
            longest = longest.max(scale);
        }
        Ok(Profile {
            method: self.method,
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
    pub fn alpha(&self, time: Ramp, scale: f32) -> f32 {
        self.curve.sample(time.enter / scale) * (1. - self.curve.sample(time.leave / scale))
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
