//! Ordered state selection, phase-sampled traversal and a separate hit layer.
//! Mover consumes the root track. The same clip ID selects the in-place pose.
mod clip;
mod state;
#[cfg(test)]
mod tests;

pub(crate) use clip::{Clip, TraversalSample};
pub use state::AnimState;

use crate::motion_bank::BankFiles;
use crate::program::GraphCompileEnv;
use crate::traversal::Variant;
use crate::{CompactPose, MotionBank, PhysicsAnimFeedback};
use anyhow::{Context, Result, ensure};
use engine_core::motion::TraversalKind;
use glam::{Quat, Vec3};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    priority: Vec<AnimState>,
    walk_threshold: f32,
    run_threshold: f32,
    blend_s: f32,
    max_blend_hip_speed_mps: Option<f32>,
    landing_s: f32,
    hit_threshold: f32,
    hit_s: f32,
}

pub struct AnimationGraph {
    pub(crate) evaluation: crate::EvaluationGraph,
    /// Only the built-in graph has a known phase-only steady locomotion path.
    pub(crate) builtin_locomotion: bool,
    rules: Rules,
    jump: Option<Clip>,
    pub(crate) variants: Vec<Variant>,
    slide: Option<Clip>,
    dash: Option<Clip>,
    chest: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct GraphPlayer {
    pub state: AnimState,
    pub time: f32,
    pub hit_weight: f32,
    hit_remaining: f32,
    hit_start: f32,
    hit_peak: f32,
    previous: Option<CompactPose>,
    blend_duration: f32,
    clip_id: Option<u64>,
    previous_impact: bool,
    initialized: bool,
}

const WALK: (&str, f32) = ("walk", 1.28);
const RUN: (&str, f32) = ("run", 2.75);

impl AnimationGraph {
    pub fn evaluation(&self) -> &crate::EvaluationGraph {
        &self.evaluation
    }

    pub(crate) fn load(
        files: &mut BankFiles,
        profile: Option<&crate::CharacterProfile>,
        fps: f32,
        env: GraphCompileEnv<'_>,
    ) -> Result<Self> {
        let path = Path::new("pose-graphs/locomotion.json");
        let rules: Rules = if let Some(rules) = files.optional_json(path)? {
            rules
        } else {
            Rules {
                priority: vec![
                    AnimState::VAULT,
                    AnimState::MANTLE,
                    AnimState::SLIDE,
                    AnimState::DASH,
                    AnimState::LAND,
                    AnimState::DOUBLE_JUMP,
                    AnimState::JUMP,
                    AnimState::FALL,
                    AnimState::RUN,
                    AnimState::WALK,
                    AnimState::IDLE,
                ],
                walk_threshold: 0.12,
                run_threshold: 1.95,
                blend_s: 0.09,
                max_blend_hip_speed_mps: Some(6.),
                landing_s: 0.24,
                hit_threshold: 2.,
                hit_s: 0.28,
            }
        };
        ensure!(
            rules.priority.last() == Some(&AnimState::IDLE)
                && rules
                    .priority
                    .iter()
                    .enumerate()
                    .all(|(i, n)| !rules.priority[..i].contains(n))
                && rules
                    .max_blend_hip_speed_mps
                    .is_none_or(|v| v.is_finite() && v > 0.)
                && rules.walk_threshold >= 0.
                && rules.walk_threshold < rules.run_threshold
                && [
                    rules.blend_s,
                    rules.landing_s,
                    rules.hit_threshold,
                    rules.hit_s
                ]
                .iter()
                .all(|x| x.is_finite() && *x > 0.),
            "invalid locomotion graph"
        );
        let program_path = Path::new("pose-graphs/evaluation.json");
        let authored = files.optional(program_path)?;
        let builtin_locomotion = authored.is_none();
        let json = match authored {
            Some(bytes) => bytes,
            None => {
                // The default program is a property of the evaluator. A standalone
                // runtime must not depend on any installed character or scene.
                serde_json::to_vec(&serde_json::json!({
                    "root":"feedback",
                    "nodes":[
                        {"id":"stride","op":"motion_match","footsteps":["foot_r","foot_l"]},
                        {"id":"smooth","op":"inertialize","input":"stride"},
                        {"id":"ground","op":"foot_ik","input":"smooth"},
                        {"id":"upper","op":"upper_body","input":"ground"},
                        {"id":"action","op":"traversal","input":"upper"},
                        {"id":"target","op":"double_jump","input":"action"},
                        {"id":"source","op":"previous"},
                        {"id":"transition","op":"blend","a":"source","b":"target","weight":"transition"},
                        {"id":"feedback","op":"hit","input":"transition"}
                    ]
                }))?
            }
        };
        let evaluation = crate::EvaluationGraph::compile_with_env(&json, env)
            .with_context(|| format!("compile {}", program_path.display()))?;
        let bones = env.bones;
        let mut variants = Vec::new();
        if let Some(profile) = profile {
            let mut names = profile.actions.keys().collect::<Vec<_>>();
            names.sort_unstable();
            for name in names {
                let Some(spec) = profile.actions[name].motion.clone() else {
                    continue;
                };
                ensure!(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
                    "invalid action name"
                );
                let clip = Clip::load(files, name, bones.len(), Some(profile))?
                    .with_context(|| format!("missing traversal track {name}"))?;
                let variant = Variant::new(name, clip, spec, fps)?;
                ensure!(
                    !variants.iter().any(|v: &Variant| v.id == variant.id),
                    "duplicate traversal id"
                );
                variants.push(variant);
            }
        }
        Ok(Self {
            evaluation,
            builtin_locomotion,
            rules,
            jump: Clip::load(files, "jump", bones.len(), profile)?,
            variants,
            slide: Clip::load(files, "slide", bones.len(), profile)?,
            dash: Clip::load(files, "dash", bones.len(), profile)?,
            chest: bones
                .iter()
                .position(|b| b.to_lowercase().contains("chest")),
        })
    }

    fn action(&self, state: AnimState, id: Option<u64>) -> Option<&Clip> {
        match state {
            AnimState::VAULT | AnimState::MANTLE => self.variant(id?).map(|v| &v.clip),
            AnimState::SLIDE => self.slide.as_ref(),
            AnimState::DASH => self.dash.as_ref(),
            AnimState::JUMP | AnimState::DOUBLE_JUMP | AnimState::FALL | AnimState::LAND => {
                self.jump.as_ref()
            }
            _ => None,
        }
    }

    pub(crate) fn sample_action(
        &self,
        sample: TraversalSample,
        pose: &mut CompactPose,
        demand: crate::BoneDemand<'_>,
    ) {
        self.action(sample.action, sample.clip_id)
            .expect("selected traversal clip")
            .sample(pose, sample.frame, demand);
    }

    pub fn locomotion(&self, speed: f32) -> (&'static str, f32) {
        if speed >= self.rules.run_threshold {
            RUN
        } else if speed >= self.rules.walk_threshold {
            WALK
        } else {
            ("idle", 1.)
        }
    }
}

impl MotionBank {
    /// Resolve an automatic gait and its authored speed. A sparse bank without
    /// an index cannot search its way out of the previous clip. Prefer another
    /// moving family in that case. Explicit clip requests bypass this policy.
    pub fn locomotion_range(&self, speed: f32) -> (Option<std::ops::Range<usize>>, f32) {
        let (family, natural) = self.graph.locomotion(speed);
        let range = self.sample_range_by_prefix(family);
        if family == "idle" {
            return (range, 0.);
        }
        if range.is_some() || self.kd_tree.is_some() || self.pose_search_dimensions().is_some() {
            return (range, natural);
        }
        let (alternate, speed) = if family == RUN.0 { WALK } else { RUN };
        if let Some(range) = self.sample_range_by_prefix(alternate) {
            return (Some(range), speed);
        }
        (self.sample_range_by_prefix("idle"), 0.)
    }
}

impl GraphPlayer {
    pub fn initialized(&self) -> bool {
        self.initialized
    }

    /// Update on the simulation side even if pose evaluation is throttled.
    pub fn advance(
        &mut self,
        bank: &MotionBank,
        signals: &PhysicsAnimFeedback,
        dt: f32,
        last: &CompactPose,
    ) -> bool {
        let next = self.next_state(bank, signals, dt);
        self.advance_to(next, bank, signals, dt, last)
    }

    pub(crate) fn next_state(
        &self,
        bank: &MotionBank,
        signals: &PhysicsAnimFeedback,
        dt: f32,
    ) -> AnimState {
        let rules = &bank.graph.rules;
        let speed = signals.velocity.x.hypot(signals.velocity.z);
        rules
            .priority
            .iter()
            .copied()
            .find(|&s| match s {
                AnimState::VAULT => signals
                    .traversal
                    .is_some_and(|p| p.kind == TraversalKind::Vault),
                AnimState::MANTLE => signals
                    .traversal
                    .is_some_and(|p| p.kind == TraversalKind::Mantle),
                AnimState::SLIDE => signals.slide_phase.is_some(),
                AnimState::DASH => signals.dashing,
                AnimState::LAND => {
                    signals.grounded
                        && ((signals.landed && self.state != AnimState::MANTLE)
                            || self.state == AnimState::LAND && self.time + dt < rules.landing_s)
                }
                AnimState::DOUBLE_JUMP => {
                    !signals.grounded && signals.jumps >= 2 && signals.velocity.y >= 0.
                }
                AnimState::JUMP => {
                    !signals.grounded && signals.jumps > 0 && signals.velocity.y >= 0.
                }
                AnimState::FALL => !signals.grounded,
                AnimState::RUN => speed >= rules.run_threshold,
                AnimState::WALK => speed >= rules.walk_threshold,
                AnimState::IDLE => true,
                _ => false,
            })
            .unwrap_or(AnimState::IDLE)
    }

    pub(crate) fn advance_to(
        &mut self,
        next: AnimState,
        bank: &MotionBank,
        signals: &PhysicsAnimFeedback,
        dt: f32,
        last: &CompactPose,
    ) -> bool {
        let rules = &bank.graph.rules;
        self.time += dt;
        let changed = next != self.state;
        if changed {
            if next != AnimState::LAND || self.state != AnimState::VAULT {
                self.clip_id = signals.traversal.map(|p| p.clip_id);
            }
            self.state = next;
            self.blend_duration = rules.blend_s;
            self.time = 0.;
            if self.initialized {
                let source = self
                    .previous
                    .get_or_insert_with(|| CompactPose::identity(0));
                source.copy_from(last);
            }
        }
        self.initialized = true;
        let impact = signals.impact_impulse >= rules.hit_threshold;
        let hit = impact && !self.previous_impact;
        if let Some(last) = signals.impact_end {
            self.previous_impact = last >= rules.hit_threshold;
        } else if impact {
            // Direct one-shot feedback supplied outside the solver.
            self.previous_impact = true;
        }
        if hit {
            self.hit_remaining = rules.hit_s;
            self.hit_start = self.hit_weight;
            self.hit_peak = (signals.impact_impulse / (rules.hit_threshold * 4.))
                .clamp(0.35, 1.)
                .max(self.hit_start);
        }
        self.hit_remaining = (self.hit_remaining - dt).max(0.);
        // Smooth attack and release in game seconds. Re-hits start at the
        // visible weight so they cannot snap the body back to neutral.
        let phase = 1. - self.hit_remaining / rules.hit_s;
        const ATTACK: f32 = 0.2;
        self.hit_weight = if phase < ATTACK {
            self.hit_start + (self.hit_peak - self.hit_start) * crate::smoothstep(phase / ATTACK)
        } else {
            self.hit_peak * crate::smoothstep((1. - phase) / (1. - ATTACK))
        };
        changed || hit
    }

    pub(crate) fn frozen_pose(&self) -> Option<&CompactPose> {
        self.previous.as_ref()
    }

    /// Choose once at the transition edge. Smoothstep peaks at 1.5 times
    /// the mean speed. This limits the contribution of the crossfade itself
    /// without slowing either animation clock, the mover or authored contacts.
    pub(crate) fn fit_transition(
        &mut self,
        bank: &MotionBank,
        sample: Option<TraversalSample>,
        locomotion: Option<Vec3>,
    ) {
        let (Some(previous), Some(speed)) = (
            self.previous.as_ref(),
            bank.graph.rules.max_blend_hip_speed_mps,
        ) else {
            return;
        };
        let target = sample
            .and_then(|s| {
                let clip = bank.graph.action(s.action, s.clip_id)?;
                let index = s.frame.floor() as usize;
                let next = (index + 1).min(clip.frames.len() - 1);
                Some(
                    clip.frames[index]
                        .hip
                        .lerp(clip.frames[next].hip, s.frame.fract()),
                )
            })
            .or(locomotion);
        if let Some(hip) = target {
            self.blend_duration = self
                .blend_duration
                .max(1.5 * previous.hip.distance(hip) / speed);
        }
    }

    pub(crate) fn transition_weight(&self, bank: &MotionBank) -> f32 {
        if self.previous.is_none() {
            return 1.;
        }
        crate::smoothstep(self.time / self.blend_duration.max(bank.graph.rules.blend_s))
    }

    pub(crate) fn traversal_sample(
        &self,
        bank: &MotionBank,
        feedback: &PhysicsAnimFeedback,
    ) -> Option<TraversalSample> {
        let action = if self.state == AnimState::LAND && self.clip_id.is_some() {
            AnimState::VAULT
        } else {
            self.state
        };
        let c = bank.graph.action(action, self.clip_id)?;
        let apex = (c.takeoff + c.landing) * 0.5;
        let speed = feedback.velocity.y / feedback.jump_speed.max(0.01);
        let (start, end, u) = match self.state {
            AnimState::JUMP | AnimState::DOUBLE_JUMP => (c.takeoff, apex, 1. - speed),
            AnimState::FALL => (apex, c.landing, -speed),
            AnimState::VAULT | AnimState::MANTLE => {
                (c.takeoff, c.landing, feedback.traversal?.phase)
            }
            AnimState::SLIDE => (c.takeoff, c.landing, feedback.slide_phase?),
            AnimState::DASH => (0., c.landing, self.time * bank.fps / c.landing),
            AnimState::LAND => (
                c.landing,
                (c.frames.len() - 1) as f32,
                self.time / bank.graph.rules.landing_s,
            ),
            _ => return None,
        };
        Some(TraversalSample {
            action,
            clip_id: self.clip_id,
            frame: start + (end - start) * u.clamp(0., 1.),
        })
    }

    pub(crate) fn double_jump(
        time: f32,
        bank: &MotionBank,
        pose: &mut CompactPose,
        demand: crate::BoneDemand<'_>,
    ) {
        let bend = (time * 9.).min(std::f32::consts::PI).sin();
        for (i, index) in bank.leg_ik_bones.iter().enumerate() {
            if let Some(j) = index
                && demand.contains(*j)
                && let Some(q) = pose.rotations.get_mut(*j)
            {
                let angle = [-0.44, 0.68, -0.2, 0.34][i] * bend;
                *q = (*q * Quat::from_rotation_x(angle)).normalize();
            }
        }
    }

    pub(crate) fn apply_hit(
        weight: f32,
        bank: &MotionBank,
        pose: &mut CompactPose,
        demand: crate::BoneDemand<'_>,
    ) {
        let graph = &bank.graph;
        if weight > 0.
            && let Some(j) = graph.chest
            && demand.contains(j)
            && let Some(q) = pose.rotations.get_mut(j)
        {
            *q = (*q * Quat::from_rotation_x(-0.32 * weight)).normalize();
        }
    }
}
