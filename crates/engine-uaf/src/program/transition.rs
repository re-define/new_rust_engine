//! On-demand source capture for stack replacements. The VM, not the update
//! clock, knows when two poses really exist (evaluation can be throttled).
use super::{
    CompactPose,
    blend::{Profile, Ramp},
};
use glam::{Quat, Vec3};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMethod {
    #[default]
    Live,
    Freeze,
    Inertial,
    DeadBlend,
}

#[derive(Clone, Debug)]
pub(super) struct Capture {
    method: BlendMethod,
    duration: f32,
    state: Samples,
}

#[derive(Clone, Debug)]
enum Samples {
    Empty,
    First {
        time: f32,
        pose: CompactPose,
        target: CompactPose,
    },
    Ready {
        time: f32,
        pose: CompactPose,
        residual: Option<Motion>,
    },
}

#[derive(Clone, Debug)]
struct Motion {
    hip: Delta,
    joints: Vec<Delta>,
}
#[derive(Clone, Copy, Debug)]
struct Delta {
    offset: Vec3,
    velocity: Vec3,
}

impl Motion {
    fn estimate(
        method: BlendMethod,
        a: &CompactPose,
        b: &CompactPose,
        prev: &CompactPose,
        prev_target: &CompactPose,
        dt: f32,
    ) -> Self {
        let relative = method == BlendMethod::Inertial;
        let delta = |offset: Vec3, motion: Vec3, target: Vec3| Delta {
            offset,
            velocity: if relative {
                (motion - target) / dt
            } else {
                motion / dt
            },
        };
        let hip = delta(a.hip - b.hip, a.hip - prev.hip, b.hip - prev_target.hip);
        let joints = a
            .rotations
            .iter()
            .zip(&b.rotations)
            .enumerate()
            .map(|(i, (&x, &y))| {
                delta(
                    crate::quat_delta_scaled_axis(x, y),
                    crate::quat_delta_scaled_axis(x, prev.rotations[i]),
                    crate::quat_delta_scaled_axis(y, prev_target.rotations[i]),
                )
            })
            .collect();
        Self { hip, joints }
    }
}

impl Capture {
    pub fn new(method: BlendMethod, duration: Option<f32>) -> Option<Box<Self>> {
        let duration = duration?;
        (method != BlendMethod::Live && duration > 0.).then(|| {
            Box::new(Self {
                method,
                duration,
                state: Samples::Empty,
            })
        })
    }
    pub fn ready(&self) -> bool {
        matches!(self.state, Samples::Ready { .. })
    }

    /// Seed an immediately ready `DeadBlend` capture from two consecutive evaluated poses
    /// `(prev, cur)` separated by `dt` seconds. Used by `BlendStack` overflow collapse and
    /// `InjectionSite` unmount/replacement to decay evicted poses smoothly without visual pop.
    pub fn from_two_poses(
        prev: &CompactPose,
        cur: &CompactPose,
        dt: f32,
        duration_s: f32,
    ) -> Option<Box<Self>> {
        if duration_s <= 1e-4 || cur.rotations.is_empty() {
            return None;
        }
        let dt = dt.max(1.0 / 240.0);
        let residual = if prev.rotations.len() == cur.rotations.len() {
            let hip_vel = (cur.hip - prev.hip) / dt;
            let joints = cur
                .rotations
                .iter()
                .zip(&prev.rotations)
                .map(|(&x, &p)| Delta {
                    offset: Vec3::ZERO,
                    velocity: crate::quat_delta_scaled_axis(x, p) / dt,
                })
                .collect();
            Some(Motion {
                hip: Delta {
                    offset: Vec3::ZERO,
                    velocity: hip_vel,
                },
                joints,
            })
        } else {
            None
        };
        Some(Box::new(Self {
            method: BlendMethod::DeadBlend,
            duration: duration_s,
            state: Samples::Ready {
                time: 0.0,
                pose: cur.clone(),
                residual,
            },
        }))
    }

    /// Store the *composite*, including other interrupted transitions. Take
    /// velocity from distinct times only. On capture the normal live blend is
    /// already applied, so the hand-off cannot introduce a positional jump.
    pub fn record(
        &mut self,
        profile: &Profile,
        time: f32,
        source: &CompactPose,
        target: &mut CompactPose,
    ) {
        let sample = Ramp {
            enter: time,
            leave: 0.,
        };
        let mut pose = target.clone();
        pose.hip = source.hip.lerp(pose.hip, profile.hip(sample));
        for (i, q) in pose.rotations.iter_mut().enumerate() {
            *q = source.rotations[i].slerp(*q, profile.joint(sample, i));
        }
        pose.values.interpolate(
            &source.values,
            |joint| profile.channel(sample, joint),
            false,
        );
        match &self.state {
            Samples::Empty if self.method == BlendMethod::Freeze => {
                self.state = Samples::Ready {
                    time,
                    pose: pose.clone(),
                    residual: None,
                };
            }
            Samples::Empty => {
                self.state = Samples::First {
                    time,
                    pose: pose.clone(),
                    target: target.clone(),
                };
            }
            Samples::First {
                time: t0,
                pose: prev,
                target: prev_target,
            } => {
                let dt = (time - t0) * self.duration;
                if dt > 1e-6 {
                    let motion =
                        Motion::estimate(self.method, &pose, target, prev, prev_target, dt);
                    self.state = Samples::Ready {
                        time,
                        pose: pose.clone(),
                        residual: Some(motion),
                    };
                }
            }
            Samples::Ready { .. } => unreachable!("source already captured"),
        }
        *target = pose;
    }

    /// Resolve the target from the captured source. The base and target keep
    /// animating. Each joint reaches the exact moving target on its own clock.
    pub fn apply(&self, profile: &Profile, time: f32, target: &mut CompactPose) {
        let Samples::Ready {
            time: start,
            pose,
            residual,
        } = &self.state
        else {
            unreachable!()
        };
        let elapsed = (time - start).max(0.) * self.duration;
        let weights = |scale: f32| {
            let t = if *start >= scale {
                1.
            } else {
                ((time - start) / (scale - start)).clamp(0., 1.)
            };
            match self.method {
                BlendMethod::Inertial => {
                    let d = 1. - t;
                    // Hermite residual with zero offset and derivative at the endpoint.
                    (t * t * (3. - 2. * t), elapsed * d * d)
                }
                BlendMethod::DeadBlend | BlendMethod::Freeze => {
                    let a = profile.curve.sample(start / scale);
                    let b = profile.curve.sample(time / scale);
                    let w = if a >= 1. {
                        1.
                    } else {
                        ((b - a) / (1. - a)).clamp(0., 1.)
                    };
                    let tau = (0.25 * self.duration * scale).clamp(0.015, 0.2);
                    (w, -tau * (-elapsed / tau).exp_m1())
                }
                BlendMethod::Live => unreachable!(),
            }
        };
        let (w, s) = weights(profile.hip);
        let d = residual.as_ref().map(|x| x.hip);
        if let Some(d) = d
            && self.method == BlendMethod::Inertial
        {
            target.hip += d.offset * (1. - w) + d.velocity * s;
        } else {
            let from = pose.hip + d.map_or(Vec3::ZERO, |d| d.velocity * s);
            target.hip = from.lerp(target.hip, w);
        }
        for (i, out) in target.rotations.iter_mut().enumerate() {
            let (w, s) = weights(profile.scale(i));
            if w >= 1. {
                continue;
            }
            let d = residual.as_ref().map(|x| x.joints[i]);
            if let Some(d) = d
                && self.method == BlendMethod::Inertial
            {
                *out = (Quat::from_scaled_axis(d.offset * (1. - w) + d.velocity * s) * *out)
                    .normalize();
            } else {
                let from = d.map_or(pose.rotations[i], |d| {
                    Quat::from_scaled_axis(d.velocity * s) * pose.rotations[i]
                });
                *out = from.slerp(*out, w);
            }
        }
        target.values.interpolate(
            &pose.values,
            |i| weights(i.map_or(1., |i| profile.scale(i))).0,
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(x: f32) -> CompactPose {
        let mut pose = CompactPose::identity(1);
        pose.hip = Vec3::X * x;
        pose.rotations[0] = Quat::from_rotation_x(x);
        pose
    }

    #[test]
    fn inertial_offsets_preserve_relative_velocity_and_converge_to_a_moving_target() {
        let profile = super::super::blend::Spec::default()
            .compile(&["arm".into()], None, None)
            .unwrap();
        let mut c = Capture::new(BlendMethod::Inertial, Some(1.)).unwrap();
        let mut target = pose(0.);
        c.record(&profile, 0., &pose(0.5), &mut target);
        let prev = target.clone();
        // Input quaternion signs may diverge between captures.
        let mut target = pose(0.02);
        target.rotations[0] = -target.rotations[0];
        c.record(&profile, 0.1, &pose(0.54), &mut target);
        let v = (target.hip.x - prev.hip.x) / 0.1;
        let dt = 0.0005;
        let mut later = pose(0.02 + dt * 0.2);
        c.apply(&profile, 0.1 + dt, &mut later);
        assert!(((later.hip.x - target.hip.x) / dt - v).abs() < 0.003);
        assert!(
            (crate::quat_delta_scaled_axis(later.rotations[0], target.rotations[0]).x / dt - v)
                .abs()
                < 0.003
        );
        let mut end = pose(0.2);
        c.apply(&profile, 1., &mut end);
        assert_eq!(end.rotations, pose(0.2).rotations);
        assert_eq!(end.hip, pose(0.2).hip);
    }

    #[test]
    fn dead_blend_moves_past_frozen_position_and_a_zero_delta_cannot_seed_velocity() {
        let profile = super::super::blend::Spec::default()
            .compile(&["arm".into()], None, None)
            .unwrap();
        let mut c = Capture::new(BlendMethod::DeadBlend, Some(1.)).unwrap();
        for _ in 0..2 {
            c.record(&profile, 0., &pose(0.), &mut pose(0.));
            assert!(!c.ready());
        }
        let mut last = pose(0.);
        c.record(&profile, 0.05, &pose(0.1), &mut last);
        assert!(c.ready());
        let mut later = pose(0.);
        c.apply(&profile, 0.1, &mut later);
        assert!(later.hip.x > last.hip.x && later.hip.x < 0.2);
        assert!(later.rotations[0].is_normalized());
        assert!((later.rotations[0].to_scaled_axis().x - later.hip.x).abs() < 1e-4);
    }
}
