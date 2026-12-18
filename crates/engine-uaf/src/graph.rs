//! Ordered state selection, phase-sampled traversal and a separate hit layer.
//! Mover consumes the root track. The same clip ID selects the in-place pose.
use crate::traversal::Variant;
use crate::{CompactPose, MotionBank, PhysicsAnimFeedback};
use anyhow::{Context, Result, ensure};
use engine_core::motion::TraversalKind;
use glam::{Quat, Vec3, Vec4};
use serde::Deserialize;
use std::{fs, path::Path};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimState {
    #[default]
    Idle,
    Walk,
    Run,
    Jump,
    DoubleJump,
    Fall,
    Vault,
    Land,
    Mantle,
    Slide,
    Dash,
}

impl AnimState {
    pub const ALL: [Self; 11] = [
        Self::Idle,
        Self::Walk,
        Self::Run,
        Self::Jump,
        Self::DoubleJump,
        Self::Fall,
        Self::Vault,
        Self::Land,
        Self::Mantle,
        Self::Slide,
        Self::Dash,
    ];
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    priority: [AnimState; AnimState::ALL.len()],
    walk_threshold: f32,
    run_threshold: f32,
    blend_s: f32,
    max_blend_hip_speed_mps: Option<f32>,
    landing_s: f32,
    hit_threshold: f32,
    hit_s: f32,
}

pub(crate) struct Clip {
    frames: Vec<CompactPose>,
    pub takeoff: f32,
    pub landing: f32,
    root: Vec<Vec4>,
}
impl Clip {
    fn load(
        dir: &Path,
        name: &str,
        count: usize,
        profile: Option<&crate::CharacterProfile>,
    ) -> Result<Option<Self>> {
        let path = dir.join("traversal").join(format!("{name}.bin"));
        if !path.exists() {
            return Ok(None);
        }
        let data = fs::read(&path)?;
        let has_root = profile
            .and_then(|p| p.actions.get(name))
            .is_some_and(|a| a.motion.is_some());
        let stride = (count + 1 + usize::from(has_root)) * 16;
        ensure!(
            data.len() >= 2 * stride && data.len().is_multiple_of(stride),
            "bad traversal clip {}",
            path.display()
        );
        let mut frames = Vec::with_capacity(data.len() / stride);
        let mut root = Vec::new();
        for frame in data.chunks_exact(stride) {
            let frame = if has_root {
                let v = Vec4::from_array(std::array::from_fn(|i| {
                    f32::from_le_bytes(frame[i * 4..i * 4 + 4].try_into().unwrap())
                }));
                ensure!(v.is_finite(), "nonfinite root track in {name}");
                root.push(v);
                &frame[16..]
            } else {
                frame
            };
            let f = |i: usize| f32::from_le_bytes(frame[4 * i..4 * i + 4].try_into().unwrap());
            let hip = Vec3::new(f(1), f(2), f(3));
            ensure!(hip.is_finite() && f(0).is_finite(), "invalid clip root");
            let mut rotations = Vec::with_capacity(count);
            for i in 1..=count {
                let j = i * 4;
                let rot = Quat::from_xyzw(f(j), f(j + 1), f(j + 2), f(j + 3));
                ensure!(
                    rot.is_finite() && rot.length_squared() > 1e-8,
                    "invalid joint in {}",
                    path.display()
                );
                rotations.push(rot.normalize());
            }
            frames.push(CompactPose {
                hip,
                rotations,
                values: Default::default(),
            });
        }
        let last = (frames.len() - 1) as f32;
        let (takeoff, landing) = profile
            .and_then(|p| p.actions.get(name))
            .and_then(|a| a.flight.as_ref())
            .map_or((0., last), |f| (f.takeoff, f.landing));
        ensure!(
            takeoff >= 0. && takeoff < landing && landing <= last,
            "invalid {name} flight window"
        );
        Ok(Some(Self {
            root,
            frames,
            takeoff,
            landing,
        }))
    }

    pub fn root_at(&self, phase: f32) -> Vec4 {
        let frame = self.takeoff + (self.landing - self.takeoff) * phase;
        let index = frame.floor() as usize;
        self.root[index].lerp(
            self.root[(index + 1).min(self.root.len() - 1)],
            frame.fract(),
        )
    }

    fn sample(&self, pose: &mut CompactPose, f: f32) {
        let i = f.floor() as usize;
        let a = &self.frames[i];
        let b = &self.frames[(i + 1).min(self.frames.len() - 1)];
        let w = f.fract();
        pose.hip = a.hip.lerp(b.hip, w);
        for ((out, x), y) in pose
            .rotations
            .iter_mut()
            .zip(&a.rotations)
            .zip(&b.rotations)
        {
            *out = x.slerp(*y, w);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TraversalSample {
    action: AnimState,
    clip_id: Option<u64>,
    frame: f32,
}

pub struct AnimationGraph {
    pub(crate) evaluation: crate::EvaluationGraph,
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
impl AnimationGraph {
    pub fn evaluation(&self) -> &crate::EvaluationGraph {
        &self.evaluation
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load(
        dir: &Path,
        bones: &[String],
        profile: Option<&crate::CharacterProfile>,
        clips: &[(std::ops::Range<usize>, String)],
        cycles: &[Option<glam::Vec2>],
        fps: f32,
        registry: &crate::TraitRegistry,
        abstract_skeleton: &crate::DefaultAbstractSkeleton,
        attribute_schema: &crate::AttributeSchema,
    ) -> Result<Self> {
        let path = dir.join("pose-graphs/locomotion.json");
        let rules: Rules = if path.exists() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            use AnimState::*;
            Rules {
                priority: [
                    Vault, Mantle, Slide, Dash, Land, DoubleJump, Jump, Fall, Run, Walk, Idle,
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
            rules.priority.last() == Some(&AnimState::Idle)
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
        let program_path = dir.join("pose-graphs/evaluation.json");
        let json = match fs::read(&program_path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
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
            Err(e) => return Err(e.into()),
        };
        let evaluation = crate::EvaluationGraph::compile_with_abstract(
            &json,
            clips,
            cycles,
            bones,
            registry,
            abstract_skeleton,
            attribute_schema,
        )
        .with_context(|| format!("compile {}", program_path.display()))?;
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
                let clip = Clip::load(dir, name, bones.len(), Some(profile))?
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
            rules,
            jump: Clip::load(dir, "jump", bones.len(), profile)?,
            variants,
            slide: Clip::load(dir, "slide", bones.len(), profile)?,
            dash: Clip::load(dir, "dash", bones.len(), profile)?,
            chest: bones
                .iter()
                .position(|b| b.to_lowercase().contains("chest")),
        })
    }

    fn action(&self, state: AnimState, id: Option<u64>) -> Option<&Clip> {
        use AnimState::*;
        match state {
            Vault | Mantle => self.variant(id?).map(|v| &v.clip),
            Slide => self.slide.as_ref(),
            Dash => self.dash.as_ref(),
            Jump | DoubleJump | Fall | Land => self.jump.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn sample_action(&self, sample: TraversalSample, pose: &mut CompactPose) {
        self.action(sample.action, sample.clip_id)
            .expect("selected traversal clip")
            .sample(pose, sample.frame);
    }

    pub fn locomotion(&self, speed: f32) -> (&'static str, f32) {
        if speed >= self.rules.run_threshold {
            ("run", 2.75)
        } else if speed >= self.rules.walk_threshold {
            ("walk", 1.28)
        } else {
            ("idle", 1.)
        }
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
        use AnimState::*;
        let rules = &bank.graph.rules;
        self.time += dt;
        let speed = signals.velocity.x.hypot(signals.velocity.z);
        let next = rules
            .priority
            .iter()
            .copied()
            .find(|s| match s {
                Vault => signals
                    .traversal
                    .is_some_and(|p| p.kind == TraversalKind::Vault),
                Mantle => signals
                    .traversal
                    .is_some_and(|p| p.kind == TraversalKind::Mantle),
                Slide => signals.slide_phase.is_some(),
                Dash => signals.dashing,
                Land => {
                    signals.grounded
                        && ((signals.landed && self.state != Mantle)
                            || self.state == Land && self.time < rules.landing_s)
                }
                DoubleJump => !signals.grounded && signals.jumps >= 2 && signals.velocity.y >= 0.,
                Jump => !signals.grounded && signals.jumps > 0 && signals.velocity.y >= 0.,
                Fall => !signals.grounded,
                Run => speed >= rules.run_threshold,
                Walk => speed >= rules.walk_threshold,
                Idle => true,
            })
            .unwrap_or(Idle);
        let changed = next != self.state;
        if changed {
            if next != Land || self.state != Vault {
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
        let smooth = |t: f32| t * t * (3. - 2. * t);
        self.hit_weight = if phase < ATTACK {
            self.hit_start + (self.hit_peak - self.hit_start) * smooth(phase / ATTACK)
        } else {
            self.hit_peak * smooth((1. - phase) / (1. - ATTACK))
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
        let u = (self.time / self.blend_duration.max(bank.graph.rules.blend_s)).clamp(0., 1.);
        u * u * (3. - 2. * u)
    }

    pub(crate) fn traversal_sample(
        &self,
        bank: &MotionBank,
        feedback: &PhysicsAnimFeedback,
    ) -> Option<TraversalSample> {
        use AnimState::*;
        let action = if self.state == Land && self.clip_id.is_some() {
            Vault
        } else {
            self.state
        };
        let c = bank.graph.action(action, self.clip_id)?;
        let apex = (c.takeoff + c.landing) * 0.5;
        let speed = feedback.velocity.y / feedback.jump_speed.max(0.01);
        let (start, end, u) = match self.state {
            Jump | DoubleJump => (c.takeoff, apex, 1. - speed),
            Fall => (apex, c.landing, -speed),
            Vault | Mantle => (c.takeoff, c.landing, feedback.traversal?.phase),
            Slide => (c.takeoff, c.landing, feedback.slide_phase?),
            Dash => (0., c.landing, self.time * bank.fps / c.landing),
            Land => (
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

    pub(crate) fn double_jump(&self, bank: &MotionBank, pose: &mut CompactPose) {
        let bend = (self.time * 9.).min(std::f32::consts::PI).sin();
        for (i, index) in bank.leg_ik_bones.iter().enumerate() {
            if let Some(j) = index
                && let Some(q) = pose.rotations.get_mut(*j)
            {
                let angle = [-0.44, 0.68, -0.2, 0.34][i] * bend;
                *q = (*q * Quat::from_rotation_x(angle)).normalize();
            }
        }
    }

    pub(crate) fn apply_hit(&self, bank: &MotionBank, pose: &mut CompactPose) {
        let graph = &bank.graph;
        if self.hit_weight > 0.
            && let Some(j) = graph.chest
            && let Some(q) = pose.rotations.get_mut(j)
        {
            *q = (*q * Quat::from_rotation_x(-0.32 * self.hit_weight)).normalize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AnimState::*;

    #[test]
    fn transition_duration_is_frozen_at_entry_and_scales_with_pose_distance() {
        let bank = crate::test_motion::bank();
        let mut player = GraphPlayer::default();
        let mut pose = CompactPose::identity(1);
        let idle = PhysicsAnimFeedback {
            grounded: true,
            ..Default::default()
        };
        let run = PhysicsAnimFeedback {
            velocity: Vec3::Z * 4.,
            ..idle
        };
        player.advance(&bank, &idle, 0., &pose);
        pose.hip = Vec3::Y * -0.65;
        assert!(player.advance(&bank, &run, 0., &pose));
        player.fit_transition(&bank, None, Some(Vec3::Y * -0.05));
        assert_eq!(player.transition_weight(&bank), 0.);
        let speed = bank.graph.rules.max_blend_hip_speed_mps.unwrap();
        let duration = player.blend_duration;
        assert!(duration > bank.graph.rules.blend_s);
        for fps in [30., 60., 120., 144.] {
            let mut last = 0.;
            for i in 0..=(fps * duration).ceil() as u32 {
                player.time = i as f32 / fps;
                let w = player.transition_weight(&bank);
                assert!(w >= last && (w - last) * 0.6 * fps <= speed + 1e-4);
                last = w;
            }
            assert_eq!(last, 1.);
        }
        assert!(player.advance(&bank, &idle, 0., &pose));
        player.fit_transition(&bank, None, Some(pose.hip + Vec3::X * 0.01));
        assert_eq!(player.blend_duration, bank.graph.rules.blend_s);
    }

    #[test]
    fn invalid_traversal_tracks_fail_before_movement() {
        let fixture = crate::test_motion::directory();
        let dir = fixture.path();
        let bank = MotionBank::load_from_dir(dir).unwrap();
        let profile = bank.profile.as_ref().unwrap();
        let valid = serde_json::to_value(&profile.actions["vault"].motion).unwrap();
        let load = || {
            Clip::load(dir, "vault", bank.bone_names.len(), Some(profile))
                .unwrap()
                .unwrap()
        };
        for (field, value) in [
            ("markers", serde_json::json!([0.7, 0.2])),
            (
                "contacts",
                serde_json::json!([[0.3, 0.2, 0.4, 0.5], null, null, null]),
            ),
            ("rate", serde_json::json!(0.0)),
        ] {
            let mut spec = valid.clone();
            spec[field] = value;
            assert!(
                Variant::new(
                    "vault",
                    load(),
                    serde_json::from_value(spec).unwrap(),
                    bank.fps
                )
                .is_err()
            );
        }
        let mut clip = load();
        clip.root.fill(Vec4::ZERO);
        assert!(
            Variant::new(
                "vault",
                clip,
                serde_json::from_value(valid).unwrap(),
                bank.fps
            )
            .is_err()
        );
    }

    #[test]
    fn no_solver_step_preserves_contact_but_a_measured_gap_rearms_it() {
        let bank = crate::test_motion::bank();
        let mut player = GraphPlayer::default();
        let last = CompactPose::identity(bank.bone_names.len());
        let mut update = |peak, end| {
            player.advance(
                &bank,
                &PhysicsAnimFeedback {
                    grounded: true,
                    impact_impulse: peak,
                    impact_end: end,
                    ..Default::default()
                },
                1. / 120.,
                &last,
            )
        };
        assert!(update(3., Some(3.)));
        assert!(!update(0., None));
        assert!(!update(3., Some(3.)));
        assert!(!update(0., Some(0.)));
        assert!(update(3., Some(0.)));
        assert!(update(3., Some(3.)));
    }

    #[test]
    fn movement_selects_traversal_then_landing_with_independent_hit_layer() {
        let bank = crate::test_motion::bank();
        assert!(bank.graph.jump.is_some() && bank.graph.variants.len() == 4);
        let mut player = GraphPlayer::default();
        let mut pose = bank.poses[0].clone();
        let mut last = CompactPose {
            rotations: std::mem::take(&mut pose.rotations),
            values: Default::default(),
            hip: pose.hip,
        };
        let mut feedback = PhysicsAnimFeedback {
            traversal: Some(crate::TraversalPose::test_vault(0.5)),
            ..Default::default()
        };
        for (expected, grounded, velocity, jumps, phase, landed) in [
            (Idle, true, Vec3::ZERO, 0, None, false),
            (Walk, true, Vec3::Z, 0, None, false),
            (Run, true, Vec3::Z * 3., 0, None, false),
            (Jump, false, Vec3::Y * 4., 1, None, false),
            (DoubleJump, false, Vec3::Y * 4., 2, None, false),
            (Fall, false, -Vec3::Y * 2., 2, None, false),
            (Land, true, Vec3::Z, 0, None, true),
            (Land, true, Vec3::Z, 0, None, false),
            (Vault, false, Vec3::Z * 4., 0, Some(0.5), false),
        ] {
            let feedback = PhysicsAnimFeedback {
                grounded,
                velocity,
                jumps,
                traversal: phase.map(crate::TraversalPose::test_vault),
                landed,
                ..Default::default()
            };
            player.advance(&bank, &feedback, 0.1, &last);
            assert_eq!(player.state, expected);
            if let Some(sample) = player.traversal_sample(&bank, &feedback) {
                bank.graph.sample_action(sample, &mut last);
            }
            assert!(last.rotations.iter().all(|q| q.is_normalized()));
        }
        feedback.impact_impulse = 8.;
        assert!(player.advance(&bank, &feedback, 0.12, &last));
        assert_eq!(player.state, Vault);
        assert!(player.hit_weight > 0.);
        let before = last.clone();
        player.apply_hit(&bank, &mut last);
        let chest = bank.graph.chest.unwrap();
        assert_ne!(last.rotations[chest], before.rotations[chest]);
        assert_eq!(last.rotations[0], before.rotations[0]);
        assert!(!player.advance(&bank, &feedback, 1., &last));
        assert_eq!(player.hit_weight, 0.);
        feedback = PhysicsAnimFeedback {
            grounded: true,
            landed: true,
            ..Default::default()
        };
        player.advance(&bank, &feedback, 0.02, &last);
        assert_eq!(player.state, Land);
        feedback.landed = false;
        player.advance(&bank, &feedback, 1., &last);
        assert_eq!(player.state, Idle);
    }
}
