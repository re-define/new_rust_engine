//! Phase-sampled traversal/action clips loaded from `traversal/<name>.bin`.

use super::{AnimState, BankFiles};
use crate::CompactPose;
use anyhow::{Result, ensure};
use glam::{Quat, Vec3, Vec4};
use std::path::Path;

pub(crate) struct Clip {
    pub(super) frames: Vec<CompactPose>,
    pub takeoff: f32,
    pub landing: f32,
    pub(super) root: Vec<Vec4>,
}

impl Clip {
    pub(super) fn load(
        files: &mut BankFiles,
        name: &str,
        count: usize,
        profile: Option<&crate::CharacterProfile>,
    ) -> Result<Option<Self>> {
        let path = Path::new("traversal").join(format!("{name}.bin"));
        let Some(data) = files.optional(&path)? else {
            return Ok(None);
        };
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

    pub(super) fn sample(&self, pose: &mut CompactPose, f: f32, demand: crate::BoneDemand<'_>) {
        let i = f.floor() as usize;
        let a = &self.frames[i];
        let b = &self.frames[(i + 1).min(self.frames.len() - 1)];
        let w = f.fract();
        pose.hip = a.hip.lerp(b.hip, w);
        let n = pose
            .rotations
            .len()
            .min(a.rotations.len())
            .min(b.rotations.len());
        demand.for_each_mut(&mut pose.rotations[..n], |i, out| {
            *out = a.rotations[i].slerp(b.rotations[i], w);
        });
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TraversalSample {
    pub(super) action: AnimState,
    pub(super) clip_id: Option<u64>,
    pub(super) frame: f32,
}
