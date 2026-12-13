//! The GPU graph and the World graph use the same conflict tracker. Resource ids
//! here are dense, frame-local indices. A subresource occupies one history slot.
use super::batches::{BatchPlan, schedule_batches};
use super::*;
use engine_core::system_graph::{AccessHistory, Dependencies};

pub(super) struct GpuPlan {
    pub total: usize,
    pub systems: Vec<GpuSystem>,
    pub culled: Vec<GpuSystem>,
    pub dependencies: Dependencies,
    pub batches: Vec<BatchPlan>,
    pub async_count: usize,
}

struct Slots(Vec<usize>);

impl Slots {
    fn new(images: &[ImageStateTrack]) -> Self {
        let mut offsets = Vec::with_capacity(images.len() + 1);
        offsets.push(0);
        for image in images {
            offsets.push(offsets.last().unwrap() + image.mips.len());
        }
        Self(offsets)
    }
    fn image(&self, id: RdgImageId) -> std::ops::Range<usize> {
        let i = id.0 as usize;
        self.0[i]..self.0[i + 1]
    }
    fn mips(&self, access: RdgImageAccess) -> std::ops::Range<usize> {
        let whole = self.image(access.id);
        let (a, b) = access.resolved_mip_range(whole.len() as u32);
        whole.start + a as usize..whole.start + b as usize
    }
    fn buffer(&self, id: RdgBufferId) -> usize {
        self.0.last().unwrap() + id.0 as usize
    }
}

impl GpuSystemGraph {
    pub(super) fn schedule(&mut self) -> GpuPlan {
        let total = self.passes.len();
        let slots = Slots::new(&self.images);
        let count = slots.0.last().unwrap() + self.buffers.len();
        let mut live = vec![false; count];
        for &image in &self.external_outputs {
            live[slots.image(image)].fill(true);
        }
        for &buffer in &self.external_buffer_outputs {
            live[slots.buffer(buffer)] = true;
        }
        // Writes can be partial (tiles, atomics, indirect ranges). Keep earlier
        // producers of that subresource, never unrelated levels of a pyramid.
        let mut culled = Vec::new();
        let mut systems = Vec::with_capacity(total);
        for system in self.passes.drain(..).rev() {
            if system.pinned
                || system
                    .image_accesses
                    .iter()
                    .any(|&a| a.usage.is_write() && live[slots.mips(a)].contains(&true))
                || system
                    .buffer_accesses
                    .iter()
                    .any(|&(id, usage)| usage.is_write() && live[slots.buffer(id)])
            {
                for &a in &system.image_accesses {
                    live[slots.mips(a)].fill(true);
                }
                for &(id, _) in &system.buffer_accesses {
                    live[slots.buffer(id)] = true;
                }
                systems.push(system);
            } else if self.capture.is_some() {
                culled.push(system);
            }
        }
        systems.reverse();
        culled.reverse();
        // Resource versions are created in declaration order, which already
        // gives a topological order. No second sort of thousands of accesses.
        let mut dependencies = Dependencies::new(systems.len());
        let mut history: Vec<AccessHistory> =
            (0..count).map(|_| AccessHistory::default()).collect();
        let mut acceleration = AccessHistory::default();
        let mut users = vec![Vec::new(); self.images.len()];
        for (i, system) in systems.iter().enumerate() {
            // The Vulkan acceleration encoder performs the physical memory
            // barriers for these opaque device addresses.
            match system.kind {
                GpuCommand::Acceleration(_) => acceleration.access(&mut dependencies, i, true),
                GpuCommand::RayQuery { .. } => acceleration.access(&mut dependencies, i, false),
                _ => {}
            }
            for &a in &system.image_accesses {
                for slot in &mut history[slots.mips(a)] {
                    slot.access(&mut dependencies, i, a.usage.is_write());
                }
                let image = a.id.0 as usize;
                if self.images[image].alias.is_some() && users[image].last() != Some(&i) {
                    users[image].push(i);
                }
            }
            for &(id, usage) in &system.buffer_accesses {
                history[slots.buffer(id)].access(&mut dependencies, i, usage.is_write());
            }
        }
        // Physical aliasing imposes additional execution dependencies, even
        // between logically unrelated images. Include those before queue choice.
        for (i, a) in users.iter().enumerate().filter(|(_, u)| !u.is_empty()) {
            let region = self.images[i].alias.unwrap();
            for (j, b) in users
                .iter()
                .enumerate()
                .skip(i + 1)
                .filter(|(_, u)| !u.is_empty())
            {
                if !region.overlaps(self.images[j].alias.unwrap()) {
                    continue;
                }
                let (first, second) = if a[0] < b[0] { (a, b) } else { (b, a) };
                let end = *first.last().unwrap();
                assert!(
                    end < second[0],
                    "overlapping live images {i} and {j} in transient heap {}",
                    region.heap_id
                );
                dependencies.add(end, second[0]);
                // Two readers of the same image are unordered. Include all
                // possible cross-queue handoffs, not just the last reader.
                if self.enable_async_compute {
                    for &from in first {
                        for &to in second {
                            if systems[from].queue == RdgQueue::AsyncCompute
                                || systems[to].queue == RdgQueue::AsyncCompute
                            {
                                dependencies.add(from, to);
                            }
                        }
                    }
                }
            }
        }
        let (batches, async_count) =
            schedule_batches(&systems, &dependencies, self.enable_async_compute);
        GpuPlan {
            total,
            systems,
            culled,
            dependencies,
            batches,
            async_count,
        }
    }
}
