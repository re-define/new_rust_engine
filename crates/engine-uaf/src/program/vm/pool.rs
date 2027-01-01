//! Worker-local pose storage. Stack operands grow from the front so custom
//! operations can borrow a slice. Cache slots grow backwards from the end.
//! Only a cold expansion moves live cache headers, never their rotations.
use super::{EvaluationGraph, EvaluationVm};
use crate::CompactPose;
use glam::Quat;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct PosePool {
    slots: Vec<CompactPose>,
    cached: usize,
    graph: u64,
    window: u8,
    used_by_parent: bool,
    peak_slots: usize,
    peak_bones: usize,
}

impl EvaluationVm {
    pub(super) fn begin_poses(&mut self, graph: &EvaluationGraph, bones: usize) {
        if self.poses.graph != graph.id {
            self.retire_pose_bindings();
            self.poses.graph = graph.id;
        }
        let pool = &mut self.poses;
        pool.cached = 0;
        pool.used_by_parent = true;
        pool.window = pool.window.wrapping_add(1);
        if pool.window == 0 {
            pool.trim(&mut self.mesh_a, &mut self.mesh_b);
            // An expired injection or dynamic layer no longer ticks its own
            // worker. The parent must retire an idle nested pool for it.
            if self
                .nested
                .as_mut()
                .is_some_and(|nested| !std::mem::take(&mut nested.poses.used_by_parent))
            {
                self.nested = None;
            }
        }
        pool.peak_bones = pool.peak_bones.max(bones);
    }

    // Even idle nested slots can own an injected schema. Keep the buffers
    // themselves warm when adjacent actors select different subgraphs.
    fn retire_pose_bindings(&mut self) {
        if self.poses.graph == 0 {
            return;
        }
        self.poses.graph = 0;
        for slot in &mut self.poses.slots {
            slot.values = Default::default();
        }
        if let Some(nested) = &mut self.nested {
            nested.retire_pose_bindings();
        }
    }
}

impl PosePool {
    #[inline]
    pub(super) fn stack(&self) -> &[CompactPose] {
        &self.slots[..self.slots.len() - self.cached]
    }

    #[inline]
    pub(super) fn stack_mut(&mut self) -> &mut [CompactPose] {
        let end = self.slots.len() - self.cached;
        &mut self.slots[..end]
    }

    #[inline]
    pub(super) fn stack_slot(&mut self, depth: usize, bones: usize) -> &mut CompactPose {
        self.reserve(depth + 1 + self.cached);
        self.slot(depth, bones)
    }

    #[inline]
    pub(super) fn cache_slot(
        &mut self,
        slot: usize,
        depth: usize,
        bones: usize,
    ) -> &mut CompactPose {
        let cached = self.cached.max(slot + 1);
        self.reserve(depth + cached);
        self.cached = cached;
        self.slot(self.slots.len() - 1 - slot, bones)
    }

    #[inline]
    pub(super) fn cached(&self, slot: usize) -> &CompactPose {
        debug_assert!(slot < self.cached);
        &self.slots[self.slots.len() - 1 - slot]
    }

    #[inline]
    fn slot(&mut self, index: usize, bones: usize) -> &mut CompactPose {
        let pose = &mut self.slots[index];
        if pose.rotations.len() != bones {
            // A dense push can swap this buffer into a long-lived actor.
            release_oversized(&mut pose.rotations, bones);
            pose.rotations.resize(bones, Quat::IDENTITY);
        }
        pose
    }

    #[inline]
    fn reserve(&mut self, needed: usize) {
        self.peak_slots = self.peak_slots.max(needed);
        if needed > self.slots.len() {
            self.grow(needed);
        }
    }

    #[cold]
    fn grow(&mut self, needed: usize) {
        let old = self.slots.len();
        let len = needed.max(old * 2);
        self.slots.resize_with(len, || CompactPose::identity(0));
        if self.cached > 0 {
            self.slots[old - self.cached..].rotate_right(len - old);
        }
    }

    /// A burst must age out of a full 256-solve window before trimming. Keep
    /// normal geometric slack to avoid thrashing on alternating blends.
    #[cold]
    fn trim(&mut self, mesh_a: &mut Vec<Quat>, mesh_b: &mut Vec<Quat>) {
        let keep = std::mem::take(&mut self.peak_slots);
        if self.slots.len() > keep.max(2) * 2 {
            self.slots.truncate(keep);
            self.slots.shrink_to_fit();
        }
        let bones = std::mem::take(&mut self.peak_bones);
        for slot in &mut self.slots {
            release_oversized(&mut slot.rotations, bones);
        }
        release_oversized(mesh_a, bones);
        release_oversized(mesh_b, bones);
    }
}

fn release_oversized(rotations: &mut Vec<Quat>, bones: usize) {
    if rotations.capacity() > bones.max(16) * 2 {
        *rotations = Vec::new();
    }
}
