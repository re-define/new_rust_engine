//! Read-only traversal tracks shared by fixed-step movement and pose evaluation.
//! Clip selection is performed exactly once, before the first displacement.
use crate::graph::{AnimationGraph, Clip};
use crate::warping::hash_name;
use anyhow::{Result, ensure};
use engine_core::motion::{
    RootMotionDelta, TraversalKind, TraversalMotion, TraversalPath, TraversalProbe,
};
use glam::{DVec3, Quat, Vec3, Vec4};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MotionSpec {
    kind: TraversalKind,
    height: f32,
    thickness: f32,
    speed: f32,
    rate: f32,
    /// Normalized end times of the approach and clearance windows.
    markers: [f32; 2],
    /// Fade in, lock, release, fade out. Right/left hand then right/left foot.
    contacts: [Option<[f32; 4]>; 4],
}

/// The root is consumed by Mover. These constraints live in the interpolated
/// render root's local space and cannot feed a second displacement back.
#[derive(Clone, Copy, Debug)]
pub struct TraversalPose {
    pub clip_id: u64,
    pub kind: TraversalKind,
    pub phase: f32,
    pub targets: [Vec3; 4],
    pub up: Vec3,
    pub forward: Vec3,
}

impl TraversalPose {
    pub fn new(path: &TraversalPath, time_s: f32, root: DVec3, mesh_rotation: Quat) -> Self {
        let inverse = mesh_rotation.inverse();
        let base = (path.probe.start - root).as_vec3();
        Self {
            clip_id: path.clip_id,
            kind: path.probe.kind,
            phase: (time_s / path.duration_s).clamp(0., 1.),
            targets: path.probe.contacts.map(|p| inverse * (base + p)),
            up: inverse * Vec3::Y,
            forward: inverse * path.probe.forward,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_vault(phase: f32) -> Self {
        Self {
            kind: TraversalKind::Vault,
            clip_id: hash_name("vault"),
            phase,
            targets: [Vec3::ZERO; 4],
            up: Vec3::Z,
            forward: Vec3::NEG_Y,
        }
    }
}

pub(crate) struct Variant {
    pub id: u64,
    pub clip: Clip,
    name: String,
    spec: MotionSpec,
    duration_s: f32,
    /// Root transforms at takeoff, both sync markers and landing.
    keys: [Vec4; 4],
}

fn smooth(t: f32) -> f32 {
    let u = t.clamp(0., 1.);
    u * u * (3. - 2. * u)
}

impl Variant {
    pub fn new(name: &str, clip: Clip, spec: MotionSpec, fps: f32) -> Result<Self> {
        let [a, b] = spec.markers;
        ensure!(
            0. < a
                && a < b
                && b < 1.
                && [spec.height, spec.thickness, spec.speed, spec.rate, fps]
                    .iter()
                    .all(|n| n.is_finite() && *n > 0.),
            "invalid traversal metrics for {name}"
        );
        for &[start, planted, release, end] in spec.contacts.iter().flatten() {
            ensure!(
                0. <= start
                    && start < planted
                    && planted <= release
                    && release <= 1.
                    && release < end
                    && end.is_finite(),
                "invalid contact times for {name}"
            );
        }
        let keys = [0., a, b, 1.].map(|phase| clip.root_at(phase));
        ensure!(
            keys.windows(2).all(|pair| pair[1].z > pair[0].z + 0.001),
            "root markers must advance in {name}"
        );
        let duration_s = (clip.landing - clip.takeoff) / (fps * spec.rate);
        ensure!(
            (0.1..=4.).contains(&duration_s),
            "invalid duration of {name}"
        );
        Ok(Self {
            id: hash_name(name),
            name: name.into(),
            duration_s,
            spec,
            clip,
            keys,
        })
    }

    fn cost(&self, probe: &TraversalProbe) -> f32 {
        let m = &self.spec;
        let distance = (probe.end - probe.start).as_vec3().dot(probe.forward);
        let authored = self.keys[3].z - self.keys[0].z;
        let depth_scale = if m.kind == TraversalKind::Vault {
            0.22
        } else {
            1.5
        };
        ((probe.height - m.height) / 0.18).powi(2)
            + ((probe.thickness - m.thickness) / depth_scale).powi(2)
            + ((probe.entry_speed - m.speed) / 2.5).powi(2)
            + ((distance - authored) / 1.5).powi(2)
    }

    pub fn weights(&self, phase: f32) -> [f32; 4] {
        self.spec.contacts.map(|window| {
            window.map_or(0., |[start, planted, release, end]| {
                smooth(((phase - start) / (planted - start)).min((end - phase) / (end - release)))
            })
        })
    }

    /// Warp each segment in the approach frame. Use authored progress for
    /// forward travel, preserve the lift curve around a crest, and distribute
    /// vertical endpoint error without straightening the airborne arc.
    fn warping(&self, p: &TraversalProbe, phase: f32) -> RootMotionDelta {
        let phase = phase.clamp(0., 1.);
        let [a, b] = self.spec.markers;
        let (s, t) = if phase <= a {
            (0, phase / a)
        } else if phase <= b {
            (1, (phase - a) / (b - a))
        } else {
            (2, (phase - b) / (1. - b))
        };
        let end = (p.end - p.start).as_vec3();
        let (near, far, entry, exit) = match p.kind {
            TraversalKind::Vault => (
                (p.face - p.radius - 0.02).max(0.),
                p.face + p.thickness + p.radius + 0.02,
                p.height + 0.02,
                p.height + 0.07,
            ),
            TraversalKind::Mantle => (
                (p.face - p.radius - 0.09).max(0.),
                (p.face - p.radius - 0.005).max(0.),
                self.keys[1].y - self.keys[0].y,
                p.height + 0.055,
            ),
        };
        let z = [0., near, far, end.dot(p.forward)];
        let y = [0., entry, exit, end.y];
        let from = self.keys[s];
        let to = self.keys[s + 1];
        let root = self.clip.root_at(phase);
        let travel = (root.z - from.z) / (to.z - from.z);
        let forward = z[s] + (z[s + 1] - z[s]) * travel;
        let vertical = root.y - from.y;
        let authored_y = to.y - from.y;
        let height_progress = if authored_y.abs() > 0.2 {
            (vertical / authored_y).clamp(0., 1.)
        } else {
            smooth(t)
        };
        let up = y[s] + vertical + (y[s + 1] - y[s] - authored_y) * height_progress;
        let side = root.x - from.x - (to.x - from.x) * travel;
        let heading = p.forward.x.atan2(p.forward.z) - p.start_yaw;
        let yaw = heading.sin().atan2(heading.cos()) * smooth(phase / a) + root.w
            - from.w
            - (to.w - from.w) * smooth(t);
        RootMotionDelta {
            translation: p.forward * forward + Vec3::Y * up + Vec3::Y.cross(p.forward) * side,
            yaw_delta: yaw,
        }
    }
}

impl AnimationGraph {
    pub fn traversal_name(&self, clip_id: u64) -> Option<&str> {
        self.variant(clip_id).map(|v| v.name.as_str())
    }
    pub fn contact_weights(&self, pose: &TraversalPose) -> [f32; 4] {
        self.variant(pose.clip_id)
            .map_or([0.; 4], |v| v.weights(pose.phase))
    }
    pub(crate) fn variant(&self, id: u64) -> Option<&Variant> {
        self.variants.iter().find(|v| v.id == id)
    }
}

impl TraversalMotion for AnimationGraph {
    fn choose(
        &self,
        probe: &TraversalProbe,
        admissible: &mut dyn FnMut(&TraversalPath) -> bool,
    ) -> Option<TraversalPath> {
        // The library is small. Check the most likely candidate first without
        // allocating a per-agent sorted list. Ties have deterministic name order.
        let mut previous = None;
        loop {
            let (cost, index) = self
                .variants
                .iter()
                .enumerate()
                .filter(|(_, v)| v.spec.kind == probe.kind)
                .map(|(i, v)| (v.cost(probe), i))
                .filter(|k| previous.is_none_or(|p| *k > p))
                .min_by(|a, b| a.0.total_cmp(&b.0))?;
            let clip = &self.variants[index];
            let path = TraversalPath {
                probe: *probe,
                clip_id: clip.id,
                duration_s: clip.duration_s,
            };
            if admissible(&path) {
                return Some(path);
            }
            previous = Some((cost, index));
        }
    }

    fn sample(&self, path: &TraversalPath, phase: f32) -> Option<RootMotionDelta> {
        let variant = self.variant(path.clip_id)?;
        (path.probe.kind == variant.spec.kind).then(|| variant.warping(&path.probe, phase))
    }
}
