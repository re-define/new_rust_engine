//! Actor-local Slot injection, UE6 UAF multi-column Chooser (`FUAFChooserPlayerNode`),
//! and hierarchical ProxyTable (`FUAFProxyPlayerNode`). All share transition, capture,
//! and pruning semantics via `Route`.
use super::{
    BlendCurve, BlendMethod, EvaluationGraph, Parameter, TraitUpdate, UafInstance,
    branch::Route,
    machine::{Condition, ConditionEval, GraphEffects},
    parameters::Layout,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::Arc};

/// UE6 `EUAFChooserEvaluationFrequency` governing when Chooser / ProxyPlayer re-evaluates.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationFrequency {
    /// Evaluates every Update (and immediately on becoming relevant).
    #[default]
    Auto,
    /// Evaluates once when becoming relevant, locking selection until deactivated.
    OnCreate,
    /// Evaluates on every Update tick.
    OnUpdate,
    /// Evaluates on becoming relevant and whenever the selected sequence loops or finishes.
    OnLoop,
}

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
pub(super) enum ChooserFilterSpec {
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
                if eval.gameplay_tags.contains(tag) {
                    return true;
                }
                if *exact {
                    return false;
                }
                eval.gameplay_tags.iter().any(|t| {
                    t.len() > tag.len()
                        && t.starts_with(tag.as_str())
                        && t.as_bytes().get(tag.len()) == Some(&b'.')
                })
            }
            Self::SpeedRange { min, max } => {
                let speed = eval.info.ctx.physics.velocity.with_y(0.0).length();
                speed >= *min && speed <= *max
            }
            Self::AngleSector { min_deg, max_deg } => {
                let v_local = (eval.info.ctx.world_rot.inverse() * eval.info.ctx.physics.velocity)
                    .with_y(0.0);
                let deg = if v_local.length_squared() > 1e-4 {
                    crate::chooser::wrap_angle_deg(v_local.x.atan2(v_local.z).to_degrees())
                } else {
                    0.0
                };
                if min_deg <= max_deg {
                    deg >= *min_deg && deg <= *max_deg
                } else {
                    deg >= *min_deg || deg <= *max_deg
                }
            }
            Self::Condition(cond) => cond.matches(eval),
        }
    }
}

/// Per-row result overrides & output parameter writes (mirrors UE6 `FChooserOutputParameter`
/// and `FUAFChooserResultSettings`).
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ChooserResultSpec {
    pub blend_s: Option<f32>,
    pub curve: Option<BlendCurve>,
    pub method: Option<BlendMethod>,
    pub rotation_space: Option<crate::BlendRotationSpace>,
    pub play_rate: Option<f32>,
    pub mirrored: Option<bool>,
    pub outputs: BTreeMap<String, Parameter>,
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

#[derive(Clone, Copy, Debug)]
pub struct SlotSelection {
    graph: u64,
    request: usize,
    target: usize,
}

#[derive(Default, Clone, Copy, Debug)]
pub(super) struct Request {
    target: usize,
    blend_s: f32,
    curve: BlendCurve,
    method: BlendMethod,
    rotation_space: crate::BlendRotationSpace,
}

pub(super) struct Slot {
    pub request: usize,
    pub options: BTreeMap<String, usize>,
}

fn default_row_weight() -> f32 {
    1.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    pub input: String,
    #[serde(default)]
    pub when: Option<Condition<String>>,
    #[serde(default)]
    pub filters: Vec<ChooserFilterSpec>,
    #[serde(default = "default_row_weight")]
    pub weight: f32,
    #[serde(default)]
    pub pose_cost_clip: Option<String>,
    #[serde(default)]
    pub settings: ChooserResultSpec,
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

pub(super) struct ChooserConfig {
    pub frequency: EvaluationFrequency,
    pub selection_mode: ChooserSelectionMode,
    pub blend_s: f32,
    pub curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}

pub(super) struct Chooser {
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
            let mut filters = Vec::with_capacity(row.filters.len());
            for f in row.filters {
                let cf = match f {
                    ChooserFilterSpec::BoolEquals { parameter, value } => {
                        CompiledFilter::BoolEquals {
                            parameter: layout.parameter(&parameter, Parameter::Bool(value))?,
                            value,
                        }
                    }
                    ChooserFilterSpec::FloatRange {
                        parameter,
                        min,
                        max,
                    } => {
                        ensure!(
                            min.is_finite() && max.is_finite() && min <= max,
                            "invalid chooser float_range [{min}, {max}]"
                        );
                        CompiledFilter::FloatRange {
                            parameter: layout.parameter(&parameter, Parameter::Float(0.0))?,
                            min,
                            max,
                        }
                    }
                    ChooserFilterSpec::GameplayTag { tag, exact } => {
                        ensure!(!tag.trim().is_empty(), "empty chooser gameplay_tag");
                        CompiledFilter::GameplayTag { tag, exact }
                    }
                    ChooserFilterSpec::SpeedRange { min, max } => {
                        ensure!(
                            min.is_finite() && max.is_finite() && min <= max,
                            "invalid chooser speed_range [{min}, {max}]"
                        );
                        CompiledFilter::SpeedRange { min, max }
                    }
                    ChooserFilterSpec::AngleSector { min_deg, max_deg } => {
                        ensure!(
                            min_deg.is_finite() && max_deg.is_finite(),
                            "invalid chooser angle_sector [{min_deg}, {max_deg}]"
                        );
                        CompiledFilter::AngleSector { min_deg, max_deg }
                    }
                    ChooserFilterSpec::Condition { condition } => {
                        CompiledFilter::Condition(condition.bind(layout)?)
                    }
                };
                filters.push(cf);
            }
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
            route.last_loop_count = 0;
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
                    && let super::Op::Sequence(seq_id) = eval.graph.nodes[node_id].op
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

/// Hierarchical actor-bound Proxy Table (mirrors UE6 `UProxyTable`), mapping
/// abstract proxy keys (e.g. `"LightAttack"`) to concrete option names (`"sword"`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyTable {
    entries: BTreeMap<String, String>,
    parent: Option<Arc<ProxyTable>>,
}

impl ProxyTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_parent(parent: Arc<ProxyTable>) -> Self {
        Self {
            entries: BTreeMap::new(),
            parent: Some(parent),
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, option: impl Into<String>) -> &mut Self {
        self.entries.insert(key.into(), option.into());
        self
    }

    /// Resolve `key` through this table and its parent fallback chain.
    pub fn resolve(&self, key: &str) -> Option<&str> {
        let mut cur = Some(self);
        for _ in 0..16 {
            let table = cur?;
            if let Some(val) = table.entries.get(key) {
                return Some(val.as_str());
            }
            cur = table.parent.as_deref();
        }
        None
    }
}

/// UE6 `FUAFProxyPlayerNode`: resolves an abstract proxy key through the actor's
/// bound `ProxyTable`, supporting `EvaluationFrequency` and smooth swap blending.
pub(super) struct ProxyPlayer {
    pub key: String,
    pub options: BTreeMap<String, usize>,
    pub frequency: EvaluationFrequency,
    pub blend_s: f32,
    pub curve: BlendCurve,
    pub method: BlendMethod,
    pub rotation_space: crate::BlendRotationSpace,
}

impl ProxyPlayer {
    pub fn preview_valid(&self, eval: &ConditionEval<'_, '_>) -> bool {
        eval.info
            .inputs
            .proxy_table
            .as_deref()
            .and_then(|t| t.resolve(&self.key))
            .is_some_and(|opt| self.options.contains_key(opt))
    }

    pub fn update(&self, route: &mut Route, branch_inputs: &[usize], eval: &ConditionEval<'_, '_>) {
        let info = eval.info;
        if info.newly_relevant {
            route.locked = false;
            route.last_loop_count = 0;
        }
        if !should_evaluate(
            self.frequency,
            info.newly_relevant,
            route,
            branch_inputs,
            eval,
        ) {
            let dt = info.ctx.dt.max(0.);
            route.elapsed += dt;
            route.advance(dt);
            return;
        }
        let target = info
            .inputs
            .proxy_table
            .as_deref()
            .and_then(|table| table.resolve(&self.key))
            .and_then(|opt| self.options.get(opt).copied())
            .unwrap_or(0);
        route.locked = matches!(
            self.frequency,
            EvaluationFrequency::OnCreate | EvaluationFrequency::OnLoop
        );
        route.switch(
            info,
            Request {
                target,
                blend_s: self.blend_s,
                curve: self.curve,
                method: self.method,
                rotation_space: self.rotation_space,
            },
        );
    }
}

fn should_evaluate(
    frequency: EvaluationFrequency,
    newly_relevant: bool,
    route: &mut Route,
    branch_inputs: &[usize],
    eval: &ConditionEval<'_, '_>,
) -> bool {
    if newly_relevant {
        return true;
    }
    match frequency {
        EvaluationFrequency::Auto | EvaluationFrequency::OnUpdate => true,
        EvaluationFrequency::OnCreate => !route.locked,
        EvaluationFrequency::OnLoop => {
            if !route.locked {
                return true;
            }
            let Some(&node_id) = branch_inputs.get(route.selected) else {
                return false;
            };
            let super::Op::Sequence(seq_id) = eval.graph.nodes[node_id].op else {
                return false;
            };
            let Some(st) = eval.clocks.states.get(seq_id) else {
                return false;
            };
            if st.just_finished || st.loops_this_update > 0 {
                route.last_loop_count = route.last_loop_count.wrapping_add(1);
                true
            } else {
                false
            }
        }
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Slot {
    pub fn update(&self, route: &mut Route, info: &TraitUpdate) {
        route.switch(info, info.inputs.slots[self.request]);
    }
}

impl Route {
    fn switch(&mut self, info: &TraitUpdate, request: Request) {
        let dt = info.ctx.dt.max(0.);
        if info.newly_relevant || self.selected != request.target {
            self.selected = request.target;
            self.elapsed = 0.;
            self.select_transition(
                request.target,
                if info.newly_relevant {
                    0.
                } else {
                    request.blend_s
                },
                request.curve,
                request.method,
                request.rotation_space,
            );
        } else {
            self.elapsed += dt;
        }
        self.advance(dt);
    }
}

impl EvaluationGraph {
    /// Resolve a slot's named subgraph, or None for its fallback.
    pub fn slot(&self, name: &str, option: Option<&str>) -> Option<SlotSelection> {
        let node = self.nodes.iter().find(|node| node.name.as_ref() == name)?;
        let super::Op::Branch(index) = node.op else {
            return None;
        };
        let super::Driver::Slot(slot) = &self.branches[index].driver else {
            return None;
        };
        let target = match option {
            Some(key) => *slot.options.get(key)?,
            None => 0,
        };
        Some(SlotSelection {
            graph: self.id,
            request: slot.request,
            target,
        })
    }
    /// The latest selection wins at the next Update. Repeated identical
    /// requests keep running the current player's clock.
    pub fn select_slot(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
    ) -> Result<()> {
        self.select_slot_with_curve(actor, selection, blend_s, BlendCurve::Smooth)
    }
    pub fn select_slot_with_curve(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
        curve: BlendCurve,
    ) -> Result<()> {
        self.select_slot_with_method(actor, selection, blend_s, curve, BlendMethod::Live)
    }
    pub fn select_slot_with_method(
        &self,
        actor: &mut UafInstance,
        selection: SlotSelection,
        blend_s: f32,
        curve: BlendCurve,
        method: BlendMethod,
    ) -> Result<()> {
        ensure!(
            selection.graph == self.id && blend_s.is_finite() && blend_s >= 0.,
            "foreign slot or invalid blend time"
        );
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.slots[selection.request] = Request {
            target: selection.target,
            blend_s,
            curve,
            method,
            rotation_space: crate::BlendRotationSpace::Local,
        };
        Ok(())
    }

    /// Bind (or clear) an actor's active UE6 `ProxyTable` for `op: "proxy_player"` nodes.
    pub fn set_proxy_table(&self, actor: &mut UafInstance, table: Option<Arc<ProxyTable>>) {
        let inputs = &mut actor.program.inputs;
        inputs.bind(self);
        inputs.proxy_table = table;
    }

    pub fn contributions<'a>(
        &'a self,
        actor: &'a UafInstance,
    ) -> impl Iterator<Item = (&'a str, f32)> {
        self.nodes
            .iter()
            .zip(&actor.program.walk.weights)
            .filter_map(move |(node, &w)| {
                (actor.program.graph_id == self.id && w > 0.).then_some((node.name.as_ref(), w))
            })
    }
}
