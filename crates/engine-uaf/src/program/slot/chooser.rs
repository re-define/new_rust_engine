//! UE6 UAF multi-column Chooser (`FUAFChooserPlayerNode`): filter compilation,
//! first-match / lowest-pose-cost / weighted-random selection, and per-row result settings.

use super::{EvaluationFrequency, Request, should_evaluate};
use crate::program::{
    BlendCurve, BlendMethod, Op, Parameter,
    branch::Route,
    machine::{Condition, ConditionEval, GraphEffects},
    parameters::Layout,
};
use anyhow::{Context, Result, ensure};
use engine_core::splitmix64;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Selection policy across rows passing all filter columns in a Chooser table.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChooserSelectionMode {
    /// Deterministic author-order first passing row.
    #[default]
    FirstMatch,
    /// Scores all passing rows against the actor's live pose / `PoseHistory` and picks lowest cost.
    LowestPoseCost,
    /// Deterministic seeded weighted random selection across passing rows (mirrors UE6 `FRandomizeColumn`).
    RandomWeighted,
}

/// Typed filter column on a Chooser row (mirrors UE6 Chooser table columns).
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ChooserFilterSpec {
    BoolEquals {
        parameter: String,
        value: bool,
    },
    FloatRange {
        parameter: String,
        min: f32,
        max: f32,
    },
    /// Matches dot-hierarchical actor gameplay tags (e.g. `"Combat.Stance"` matches `"Combat.Stance.Guard"`).
    GameplayTag {
        tag: String,
        #[serde(default)]
        exact: bool,
    },
    /// Matches actor horizontal speed (`||velocity.xz||`) in `[min, max]` m/s directly.
    SpeedRange {
        min: f32,
        max: f32,
    },
    /// Matches signed horizontal angle (degrees in `[-180, 180]`) between facing and velocity.
    AngleSector {
        min_deg: f32,
        max_deg: f32,
    },
    Condition {
        condition: Condition<String>,
    },
}

enum CompiledFilter {
    BoolEquals {
        parameter: usize,
        value: bool,
    },
    FloatRange {
        parameter: usize,
        min: f32,
        max: f32,
    },
    GameplayTag {
        tag: String,
        exact: bool,
    },
    SpeedRange {
        min: f32,
        max: f32,
    },
    AngleSector {
        min_deg: f32,
        max_deg: f32,
    },
    Condition(Condition<usize>),
}

impl CompiledFilter {
    fn compile(spec: ChooserFilterSpec, layout: &mut Layout) -> Result<Self> {
        Ok(match spec {
            ChooserFilterSpec::BoolEquals { parameter, value } => Self::BoolEquals {
                parameter: layout.parameter(&parameter, Parameter::Bool(value))?,
                value,
            },
            ChooserFilterSpec::FloatRange {
                parameter,
                min,
                max,
            } => {
                ensure!(
                    min.is_finite() && max.is_finite() && min <= max,
                    "invalid chooser float_range [{min}, {max}]"
                );
                Self::FloatRange {
                    parameter: layout.parameter(&parameter, Parameter::Float(0.0))?,
                    min,
                    max,
                }
            }
            ChooserFilterSpec::GameplayTag { tag, exact } => {
                ensure!(!tag.trim().is_empty(), "empty chooser gameplay_tag");
                Self::GameplayTag { tag, exact }
            }
            ChooserFilterSpec::SpeedRange { min, max } => {
                ensure!(
                    min.is_finite() && max.is_finite() && min <= max,
                    "invalid chooser speed_range [{min}, {max}]"
                );
                Self::SpeedRange { min, max }
            }
            ChooserFilterSpec::AngleSector { min_deg, max_deg } => {
                ensure!(
                    min_deg.is_finite() && max_deg.is_finite(),
                    "invalid chooser angle_sector [{min_deg}, {max_deg}]"
                );
                Self::AngleSector { min_deg, max_deg }
            }
            ChooserFilterSpec::Condition { condition } => Self::Condition(condition.bind(layout)?),
        })
    }

    fn matches(&self, eval: &ConditionEval<'_, '_>) -> bool {
        match self {
            Self::BoolEquals { parameter, value } => {
                matches!(eval.info.inputs.values[*parameter], Parameter::Bool(b) if b == *value)
            }
            Self::FloatRange {
                parameter,
                min,
                max,
            } => {
                matches!(
                    eval.info.inputs.values[*parameter],
                    Parameter::Float(v) if v >= *min && v <= *max
                )
            }
            Self::GameplayTag { tag, exact } => {
                crate::traits::matches_gameplay_tag(eval.gameplay_tags, tag, *exact)
            }
            Self::SpeedRange { min, max } => {
                let speed = eval.info.ctx.physics.velocity.with_y(0.0).length();
                speed >= *min && speed <= *max
            }
            Self::AngleSector { min_deg, max_deg } => {
                let v_local = (eval.info.ctx.world_rot.inverse() * eval.info.ctx.physics.velocity)
                    .with_y(0.0);
                let deg = if v_local.length_squared() > 1e-4 {
                    v_local.x.atan2(v_local.z).to_degrees()
                } else {
                    0.0
                };
                crate::chooser::in_angle_sector(deg, *min_deg, *max_deg)
            }
            Self::Condition(cond) => cond.matches(eval),
        }
    }
}

/// Per-row result overrides & output parameter writes (mirrors UE6 `FChooserOutputParameter`
/// and `FUAFChooserResultSettings`).
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ChooserResultSpec {
    blend_s: Option<f32>,
    curve: Option<BlendCurve>,
    method: Option<BlendMethod>,
    rotation_space: Option<crate::BlendRotationSpace>,
    play_rate: Option<f32>,
    mirrored: Option<bool>,
    outputs: BTreeMap<String, Parameter>,
}

struct CompiledResultSettings {
    blend_s: Option<f32>,
    curve: Option<BlendCurve>,
    method: Option<BlendMethod>,
    rotation_space: Option<crate::BlendRotationSpace>,
    play_rate: Option<f32>,
    mirrored: Option<bool>,
    outputs: Vec<(usize, Parameter)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::program) struct Row {
    pub input: String,
    #[serde(default)]
    when: Option<Condition<String>>,
    #[serde(default)]
    filters: Vec<ChooserFilterSpec>,
    #[serde(default = "crate::unit_f32")]
    weight: f32,
    #[serde(default)]
    pose_cost_clip: Option<String>,
    #[serde(default)]
    settings: ChooserResultSpec,
}

impl Row {
    pub fn scope(&mut self, prefix: &str) {
        if let Some(cond) = &mut self.when {
            cond.scope(prefix);
        }
        for f in &mut self.filters {
            if let ChooserFilterSpec::Condition { condition } = f {
                condition.scope(prefix);
            }
        }
    }
}

struct CompiledRow {
    when: Option<Condition<usize>>,
    filters: Vec<CompiledFilter>,
    weight: f32,
    pose_cost_sample: Option<usize>,
    settings: CompiledResultSettings,
}

impl CompiledRow {
    fn passes(&self, eval: &ConditionEval<'_, '_>) -> bool {
        if let Some(when) = &self.when
            && !when.matches(eval)
        {
            return false;
        }
        self.filters.iter().all(|f| f.matches(eval))
    }
}

pub(in crate::program) struct ChooserConfig {
    pub frequency: EvaluationFrequency,
    pub selection_mode: ChooserSelectionMode,
    pub blend_s: f32,
    pub curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}

pub(in crate::program) struct Chooser {
    rows: Vec<CompiledRow>,
    frequency: EvaluationFrequency,
    selection_mode: ChooserSelectionMode,
    blend_s: f32,
    curve: BlendCurve,
    method: BlendMethod,
    rotation_space: crate::BlendRotationSpace,
}

impl Chooser {
    pub fn compile(
        rows: Vec<Row>,
        config: ChooserConfig,
        clips: &[(std::ops::Range<usize>, String)],
        layout: &mut Layout,
        mut child: impl FnMut(&str) -> Result<usize>,
        inputs: &mut Vec<usize>,
    ) -> Result<Self> {
        ensure!(
            !rows.is_empty() && config.blend_s.is_finite() && config.blend_s >= 0.,
            "invalid chooser rows or blend time"
        );
        let mut compiled = Vec::with_capacity(rows.len());
        for row in rows {
            ensure!(
                row.weight.is_finite() && row.weight > 0.0,
                "invalid chooser row weight"
            );
            if let Some(b) = row.settings.blend_s {
                ensure!(b.is_finite() && b >= 0.0, "invalid chooser row blend_s");
            }
            if let Some(r) = row.settings.play_rate {
                ensure!(r.is_finite() && r > 0.0, "invalid chooser row play_rate");
            }
            inputs.push(child(&row.input)?);
            let when = row.when.map(|c| c.bind(layout)).transpose()?;
            let filters = row
                .filters
                .into_iter()
                .map(|f| CompiledFilter::compile(f, layout))
                .collect::<Result<Vec<_>>>()?;
            let pose_cost_sample = match row.pose_cost_clip {
                Some(clip_name) => {
                    let (range, _) = clips
                        .iter()
                        .find(|(r, name)| name == &clip_name && !r.is_empty())
                        .with_context(|| {
                            format!("chooser pose_cost_clip references unknown clip '{clip_name}'")
                        })?;
                    Some(range.start)
                }
                None => None,
            };
            let mut outputs = Vec::with_capacity(row.settings.outputs.len());
            for (param, value) in row.settings.outputs {
                let id = layout.parameter(&param, value)?;
                outputs.push((id, value));
            }
            compiled.push(CompiledRow {
                when,
                filters,
                weight: row.weight,
                pose_cost_sample,
                settings: CompiledResultSettings {
                    blend_s: row.settings.blend_s,
                    curve: row.settings.curve,
                    method: row.settings.method,
                    rotation_space: row.settings.rotation_space,
                    play_rate: row.settings.play_rate,
                    mirrored: row.settings.mirrored,
                    outputs,
                },
            });
        }
        Ok(Self {
            rows: compiled,
            frequency: config.frequency,
            selection_mode: config.selection_mode,
            blend_s: config.blend_s,
            curve: config.curve,
            method: config.method,
            rotation_space: config.rotation_space,
        })
    }

    /// Priming query used by UE6 `FUAFStateAnimTaskIsValidCondition`: returns true
    /// when at least one non-fallback row currently passes all filters/conditions.
    pub fn preview_valid(&self, eval: &ConditionEval<'_, '_>) -> bool {
        self.rows.iter().any(|r| r.passes(eval))
    }

    fn select_row(&self, eval: &ConditionEval<'_, '_>, seed: u64) -> Option<usize> {
        match self.selection_mode {
            ChooserSelectionMode::FirstMatch => self.rows.iter().position(|row| row.passes(eval)),
            ChooserSelectionMode::LowestPoseCost => {
                let bank = eval.info.ctx.bank;
                let feet = eval.info.history.foot_features(false);
                let mut best: Option<(usize, f32)> = None;
                for (i, row) in self.rows.iter().enumerate() {
                    if !row.passes(eval) {
                        continue;
                    }
                    let cost = row.pose_cost_sample.and_then(|s| bank.poses.get(s)).map_or(
                        f32::MAX * 0.5,
                        |pose| {
                            if let Some(live_feet) = feet {
                                pose.feet
                                    .iter()
                                    .zip(&live_feet)
                                    .map(|(&a, &b)| (a - b) * (a - b))
                                    .sum::<f32>()
                            } else {
                                (pose.ground_velocity.length()
                                    - eval.info.ctx.trajectory.desired_speed)
                                    .powi(2)
                            }
                        },
                    );
                    if best.is_none_or(|(_, best_cost)| cost < best_cost) {
                        best = Some((i, cost));
                    }
                }
                best.map(|(i, _)| i)
            }
            ChooserSelectionMode::RandomWeighted => {
                // Zero-allocation two-pass weighted selection.
                let mut total = 0.0f32;
                let mut any = false;
                for row in &self.rows {
                    if row.passes(eval) {
                        total += row.weight;
                        any = true;
                    }
                }
                if !any || total <= 0.0 {
                    return None;
                }
                // Deterministic splitmix64 draw in [0, total).
                let h = splitmix64(seed);
                let u = ((h >> 11) as f64 / ((1u64 << 53) as f64)) as f32 * total;
                let mut cumulative = 0.0f32;
                let mut last_passing = None;
                for (i, row) in self.rows.iter().enumerate() {
                    if row.passes(eval) {
                        cumulative += row.weight;
                        last_passing = Some(i);
                        if u < cumulative {
                            return Some(i);
                        }
                    }
                }
                last_passing
            }
        }
    }

    pub fn update(
        &self,
        route: &mut Route,
        branch_inputs: &[usize],
        eval: &ConditionEval<'_, '_>,
        seed: u64,
        effects: &mut GraphEffects,
    ) {
        let info = eval.info;
        if info.newly_relevant {
            route.locked = false;
        }
        let should_eval = should_evaluate(
            self.frequency,
            info.newly_relevant,
            route,
            branch_inputs,
            eval,
        );
        if !should_eval {
            let dt = info.ctx.dt.max(0.);
            route.elapsed += dt;
            route.advance(dt);
            return;
        }
        let elapsed = if info.newly_relevant {
            0.
        } else {
            route.elapsed + info.ctx.dt.max(0.)
        };
        let row_eval = ConditionEval {
            elapsed_s: elapsed,
            time_ignoring_reentry_s: elapsed,
            ..*eval
        };
        let selected_row = self.select_row(&row_eval, seed);
        let req = match selected_row {
            Some(row_idx) => {
                let row = &self.rows[row_idx];
                // Emit UE6 `FChooserOutputParameter` writes & result settings for the winning row.
                for &(param_id, value) in &row.settings.outputs {
                    effects.param_writes.push((param_id, value));
                }
                if let Some(rate) = row.settings.play_rate
                    && let Some(&node_id) = branch_inputs.get(row_idx + 1)
                    && let Op::Sequence(seq_id) = eval.graph.nodes[node_id].op
                {
                    effects.sequence_rates.push((seq_id, rate));
                }
                if let Some(m) = row.settings.mirrored {
                    effects.mirrored = Some(m);
                }
                Request {
                    target: row_idx + 1,
                    blend_s: row.settings.blend_s.unwrap_or(self.blend_s),
                    curve: row.settings.curve.unwrap_or(self.curve),
                    method: row.settings.method.unwrap_or(self.method),
                    rotation_space: row.settings.rotation_space.unwrap_or(self.rotation_space),
                }
            }
            None => Request {
                target: 0,
                blend_s: self.blend_s,
                curve: self.curve,
                method: self.method,
                rotation_space: self.rotation_space,
            },
        };
        route.locked = matches!(
            self.frequency,
            EvaluationFrequency::OnCreate | EvaluationFrequency::OnLoop
        );
        route.switch(info, req);
    }
}
