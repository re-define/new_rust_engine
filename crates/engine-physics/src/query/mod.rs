//! Game-side scene queries. The only shared data with a running solver are immutable shapes.
//! Static and dynamic/kinematic proxies live in separate `Qbvh` trees with independent floating
//! origins so moving bodies and 128 m boundary crossings never trigger refits or rebalances across
//! static world geometry.

mod exact_cast;
#[cfg(test)]
mod tests;
mod view;
mod world;

use crate::geometry::{local_pose, world_to_local};
use crate::{BodyKind, PhysicsShape};
use engine_core::EntityId;
use glam::{DVec3, Quat, Vec3};
use rapier3d::parry::{
    bounding_volume::BoundingVolume,
    partitioning::{Qbvh, QbvhUpdateWorkspace},
};
use rapier3d::prelude::{Aabb, Isometry};

pub use view::QueryView;
pub use world::QueryWorld;

/// Static QBVH floating-origin slack (4 km -> f32 precision < 0.25 mm) so routine 128 m/256 m
/// dynamic origin rebases never dirty or rebalance the static world QBVH.
const STATIC_ORIGIN_REBASE_THRESHOLD_M: f64 = 4096.0;
/// Thresholds above which a dynamic body generates velocity-extrapolated substep query poses.
const DYNAMIC_EXTRAP_LIN_STEP_M: f32 = 0.02;
const DYNAMIC_EXTRAP_ANG_STEP_RAD: f32 = 0.01;

struct Proxy {
    id: EntityId,
    kind: BodyKind,
    owner: Option<EntityId>,
    memberships: u32,
    filter: u32,
    walkable: bool,
    surface: Option<Vec3>,
    shape: PhysicsShape,
    /// Authoritative world position (completed solver pose for `Dynamic`, target for `Kinematic`/`Static`).
    position: DVec3,
    /// Authoritative world rotation (completed solver pose for `Dynamic`, target for `Kinematic`/`Static`).
    rotation: Quat,
    /// Current final local pose in its partition's floating origin (`static_origin` or `origin`).
    pose: Isometry<f32>,
    /// Pose at the start of the current frame (before `Kinematic` target motion or `Dynamic`
    /// velocity extrapolation) for exact per-substep `support_delta` calculation.
    prev_pose: Isometry<f32>,
    /// Latest linear/angular velocities for `Dynamic` bodies (used for predictive substep queries).
    linvel: Vec3,
    angvel: Vec3,
    /// Intermediate substep poses (`0..intermediate_steps`). The final substep pose is always in `pose`.
    samples: Option<usize>,
}

impl Proxy {
    fn aabb(&self, samples: &[Isometry<f32>], count: usize) -> Aabb {
        let mut bounds = self.shape.0.compute_aabb(&self.pose);
        if let Some(offset) = self.samples {
            for pose in &samples[offset..offset + count] {
                bounds.merge(&self.shape.0.compute_aabb(pose));
            }
        }
        bounds
    }

    #[inline]
    fn pose_at<'a>(
        &'a self,
        samples: &'a [Isometry<f32>],
        step: Option<usize>,
    ) -> &'a Isometry<f32> {
        match (self.samples, step) {
            (Some(start), Some(step)) => &samples[start + step],
            _ => &self.pose,
        }
    }

    #[inline]
    fn step_poses(
        &self,
        samples: &[Isometry<f32>],
        intermediate_steps: usize,
        step: Option<usize>,
    ) -> (Isometry<f32>, Isometry<f32>) {
        let Some(start) = self.samples else {
            return (self.prev_pose, self.pose);
        };
        debug_assert!(intermediate_steps > 0);
        let step = step.unwrap_or(intermediate_steps).min(intermediate_steps);
        let prev = if step == 0 {
            self.prev_pose
        } else {
            samples[start + step - 1]
        };
        let cur = if step < intermediate_steps {
            samples[start + step]
        } else {
            self.pose
        };
        (prev, cur)
    }

    #[inline]
    fn needs_dynamic_extrapolation(&self, dt: f32) -> bool {
        self.linvel.length() * dt > DYNAMIC_EXTRAP_LIN_STEP_M
            || self.angvel.length() * dt > DYNAMIC_EXTRAP_ANG_STEP_RAD
    }

    fn extrapolated_pose(&self, origin: DVec3, dt: f32) -> Isometry<f32> {
        let pos = self.position + self.linvel.as_dvec3() * f64::from(dt);
        let ang_speed = self.angvel.length();
        let rot = if ang_speed > 1e-5 {
            (Quat::from_axis_angle(self.angvel / ang_speed, ang_speed * dt) * self.rotation)
                .normalize()
        } else {
            self.rotation
        };
        local_pose(origin, pos, rot)
    }
}

#[derive(Default)]
struct ProxyPartition {
    proxies: Vec<Proxy>,
    tree: Qbvh<u32>,
    workspace: QbvhUpdateWorkspace,
    dirty: bool,
    rebalance_needed: bool,
    edits_since_rebalance: u32,
    #[cfg(test)]
    rebalance_count: u64,
}

impl ProxyPartition {
    const REBALANCE_EDIT_THRESHOLD: u32 = 64;

    fn mark(&mut self, index: u32) {
        self.tree.pre_update_or_insert(index);
        self.dirty = true;
        self.edits_since_rebalance = self.edits_since_rebalance.saturating_add(1);
    }

    fn mark_structural(&mut self, index: u32) {
        self.tree.pre_update_or_insert(index);
        self.dirty = true;
        self.rebalance_needed = true;
    }

    fn refit(&mut self, samples: &[Isometry<f32>], intermediate_steps: usize) {
        if !self.dirty {
            return;
        }
        const MARGIN: f32 = 0.01;
        // Parry 0.17 appends nodes during insertion even when rebalance has
        // accumulated a free list. Bound both backing arrays relative to the
        // live dense partition, leaving slack for ordinary boundary crossings.
        let budget = self.proxies.len().saturating_mul(2).max(64);
        let compact = self.proxies.is_empty()
            || self.tree.raw_nodes().len() > budget
            || self.tree.raw_proxies().len() > budget;
        let rebalance =
            self.rebalance_needed || self.edits_since_rebalance >= Self::REBALANCE_EDIT_THRESHOLD;
        if compact {
            // A fresh tree also discards pending dirty node indices and old capacities.
            self.tree = Qbvh::default();
            self.workspace = QbvhUpdateWorkspace::default();
            if !self.proxies.is_empty() {
                self.tree.clear_and_rebuild(
                    self.proxies.iter().enumerate().map(|(slot, proxy)| {
                        (slot as u32, proxy.aabb(samples, intermediate_steps))
                    }),
                    MARGIN,
                );
            }
        } else {
            self.tree.refit(MARGIN, &mut self.workspace, |&i| {
                self.proxies[i as usize].aabb(samples, intermediate_steps)
            });
            if rebalance {
                self.tree.rebalance(MARGIN, &mut self.workspace);
            }
        }
        if compact || rebalance {
            self.rebalance_needed = false;
            self.edits_since_rebalance = 0;
            #[cfg(test)]
            {
                self.rebalance_count += 1;
            }
        }
        self.dirty = false;
    }

    fn rebase(&mut self, old_origin: DVec3, new_origin: DVec3) {
        let shift_v = world_to_local(new_origin, old_origin);
        for (i, p) in self.proxies.iter_mut().enumerate() {
            p.pose.translation.vector += shift_v;
            p.prev_pose.translation.vector += shift_v;
            // Uniform translation preserves QBVH topology: refit only, never force rebalance.
            self.tree.pre_update_or_insert(i as u32);
        }
        if !self.proxies.is_empty() {
            self.dirty = true;
        }
    }

    fn remove(&mut self, slot: u32) -> Option<EntityId> {
        self.proxies.swap_remove(slot as usize);
        let tail = self.proxies.len() as u32;
        self.tree.remove(tail);
        self.dirty = true;
        self.rebalance_needed = true;
        if slot != tail {
            self.mark_structural(slot);
            Some(self.proxies[slot as usize].id)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct ProxySlot {
    is_static: bool,
    slot: u32,
}
