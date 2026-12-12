//! Ordered state selection, phase-sampled traversal and a separate hit layer.
//! The Mover owns displacement. Clip root travel never moves the capsule.
use crate::{CompactPose, MotionBank, PhysicsAnimFeedback};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec3};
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    priority: [AnimState; 8],
    walk_threshold: f32,
    run_threshold: f32,
    blend_s: f32,
    landing_s: f32,
    hit_threshold: f32,
    hit_s: f32,
}

struct Clip {
    frames: Vec<CompactPose>,
    takeoff: f32,
    landing: f32,
    palm: Option<[f32; 4]>,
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
        let stride = (count + 1) * 16;
        ensure!(
            data.len() >= 2 * stride && data.len().is_multiple_of(stride),
            "bad traversal clip {}",
            path.display()
        );
        let mut frames = Vec::with_capacity(data.len() / stride);
        for frame in data.chunks_exact(stride) {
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
            frames.push(CompactPose { hip, rotations });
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
        let palm = profile
            .and_then(|p| p.actions.get(name))
            .and_then(|a| a.palm);
        if let Some([a, b, c, d]) = palm {
            ensure!(
                0. <= a && a < b && b <= c && c < d && d <= last,
                "invalid {name} palm window"
            );
        }
        Ok(Some(Self {
            palm,
            frames,
            takeoff,
            landing,
        }))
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
    vault: bool,
    frame: f32,
}

pub struct AnimationGraph {
    pub(crate) evaluation: crate::EvaluationGraph,
    rules: Rules,
    jump: Option<Clip>,
    vault: Option<Clip>,
    chest: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct GraphPlayer {
    pub state: AnimState,
    pub time: f32,
    pub hit_weight: f32,
    hit_remaining: f32,
    hit_peak: f32,
    previous: Option<CompactPose>,
    landed_from_vault: bool,
    previous_impact: bool,
    initialized: bool,
}
impl AnimationGraph {
    pub fn evaluation(&self) -> &crate::EvaluationGraph {
        &self.evaluation
    }

    pub(crate) fn load(
        dir: &Path,
        bones: &[String],
        profile: Option<&crate::CharacterProfile>,
        clips: &[(std::ops::Range<usize>, String)],
    ) -> Result<Self> {
        let path = dir.join("pose-graphs/locomotion.json");
        let rules: Rules = if path.exists() {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            serde_json::from_str(include_str!(
                "../../../assets/motion/pose-graphs/locomotion.json"
            ))?
        };
        ensure!(
            rules.priority.last() == Some(&AnimState::Idle)
                && rules
                    .priority
                    .iter()
                    .enumerate()
                    .all(|(i, n)| !rules.priority[..i].contains(n))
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
                include_bytes!("../../../assets/motion/pose-graphs/evaluation.json").to_vec()
            }
            Err(e) => return Err(e.into()),
        };
        let evaluation = crate::EvaluationGraph::compile(&json, clips)
            .with_context(|| format!("compile {}", program_path.display()))?;
        Ok(Self {
            evaluation,
            rules,
            jump: Clip::load(dir, "jump", bones.len(), profile)?,
            vault: Clip::load(dir, "vault", bones.len(), profile)?,
            chest: bones
                .iter()
                .position(|b| b.to_lowercase().contains("chest")),
        })
    }

    pub(crate) fn sample_action(&self, sample: TraversalSample, pose: &mut CompactPose) {
        let clip = if sample.vault {
            &self.vault
        } else {
            &self.jump
        };
        clip.as_ref()
            .expect("selected traversal clip")
            .sample(pose, sample.frame);
    }

    /// Align the supporting wrist during the authored palm window. Preserve
    /// lateral motion and leave collision and root travel with the Mover.
    pub(crate) fn align_palm(
        &self,
        phase: f32,
        contact: crate::traits::VaultContact,
        wrists: &[usize],
        global: &[Mat4],
        palette: &mut [Mat4],
    ) {
        let Some(clip) = &self.vault else { return };
        let Some([start, planted, release, end]) = clip.palm else {
            return;
        };
        let frame = clip.takeoff + phase * (clip.landing - clip.takeoff);
        if frame <= start || frame >= end {
            return;
        }
        let Some(wrist) = wrists
            .iter()
            .filter_map(|&j| global.get(j))
            .map(|m| m.w_axis.truncate())
            .min_by(|a, b| a.dot(contact.up).total_cmp(&b.dot(contact.up)))
        else {
            return;
        };
        let weight = ((frame - start) / (planted - start))
            .min((end - frame) / (end - release))
            .clamp(0., 1.);
        let error = contact.point - wrist;
        let offset = contact.up * (error.dot(contact.up) + 0.1).clamp(-0.7, 0.15)
            + contact.forward * error.dot(contact.forward).clamp(-0.32, 0.32);
        let delta = (offset * (weight * weight * (3. - 2. * weight))).extend(0.);
        for m in palette {
            m.w_axis += delta;
        }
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
                Vault => signals.vault_phase.is_some(),
                Land => {
                    signals.grounded
                        && (signals.landed || self.state == Land && self.time < rules.landing_s)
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
            self.landed_from_vault = next == Land && self.state == Vault;
            self.state = next;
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
        self.previous_impact = impact;
        self.hit_remaining = (self.hit_remaining - dt).max(0.);
        if hit {
            self.hit_remaining = rules.hit_s;
            self.hit_peak = (signals.impact_impulse / (rules.hit_threshold * 4.)).clamp(0.35, 1.);
        }
        self.hit_weight = self.hit_peak * (self.hit_remaining / rules.hit_s).powi(2);
        changed || hit
    }

    pub(crate) fn frozen_pose(&self) -> Option<&CompactPose> {
        self.previous.as_ref()
    }

    pub(crate) fn transition_weight(&self, bank: &MotionBank) -> f32 {
        if self.previous.is_none() {
            return 1.;
        }
        let u = (self.time / bank.graph.rules.blend_s).clamp(0., 1.);
        u * u * (3. - 2. * u)
    }

    pub(crate) fn traversal_sample(
        &self,
        bank: &MotionBank,
        feedback: &PhysicsAnimFeedback,
    ) -> Option<TraversalSample> {
        use AnimState::*;
        let vault = self.state == Vault || (self.state == Land && self.landed_from_vault);
        let c = if vault {
            bank.graph.vault.as_ref()
        } else {
            bank.graph.jump.as_ref()
        }?;
        let apex = (c.takeoff + c.landing) * 0.5;
        let speed = feedback.velocity.y / feedback.jump_speed.max(0.01);
        let (start, end, u) = match self.state {
            Jump | DoubleJump => (c.takeoff, apex, 1. - speed),
            Fall => (apex, c.landing, -speed),
            Vault => (c.takeoff, c.landing, feedback.vault_phase.unwrap_or(0.)),
            Land => (
                c.landing,
                (c.frames.len() - 1) as f32,
                self.time / bank.graph.rules.landing_s,
            ),
            _ => return None,
        };
        Some(TraversalSample {
            vault,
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
    fn movement_selects_traversal_then_landing_with_independent_hit_layer() {
        let bank = MotionBank::load_from_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/motion"),
        )
        .unwrap();
        assert!(bank.graph.jump.is_some() && bank.graph.vault.is_some());
        let mut player = GraphPlayer::default();
        let mut pose = bank.poses[0].clone();
        let mut last = CompactPose {
            rotations: std::mem::take(&mut pose.rotations),
            hip: pose.hip,
        };
        let mut feedback = PhysicsAnimFeedback {
            vault_phase: Some(0.5),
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
                vault_phase: phase,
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
