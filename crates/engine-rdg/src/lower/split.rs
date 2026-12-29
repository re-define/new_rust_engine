//! A single barrier list per producer/consumer pair. Sets and waits in the
//! output packet must carry identical barriers, even for a merged render pass.
use crate::{BarrierPlan, CompiledPassSubmit, HashMap, ImageBarrierDesc, MAX_SPLIT_BARRIER_EVENTS};

const _: () = assert!(MAX_SPLIT_BARRIER_EVENTS <= u32::BITS as usize);

#[derive(Clone, Copy, Default)]
pub(super) struct PassEvents {
    pub sets: u32,
    pub waits: u32,
}

pub(super) struct SplitEvents {
    passes: Vec<PassEvents>,
    pairs: HashMap<(usize, usize), usize>,
    plans: Vec<BarrierPlan>,
}

impl SplitEvents {
    pub(super) fn new(pass_count: usize) -> Self {
        Self {
            passes: vec![PassEvents::default(); pass_count],
            pairs: HashMap::new(),
            plans: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.plans.len()
    }

    pub(super) fn pass(&self, index: usize) -> PassEvents {
        self.passes[index]
    }

    pub(super) fn try_add(
        &mut self,
        producer: usize,
        consumer: usize,
        barrier: ImageBarrierDesc,
    ) -> bool {
        use std::collections::hash_map::Entry;
        let idx = match self.pairs.entry((producer, consumer)) {
            Entry::Occupied(pair) => *pair.get(),
            Entry::Vacant(pair) => {
                let idx = self.plans.len();
                if idx == MAX_SPLIT_BARRIER_EVENTS {
                    return false;
                }
                self.passes[producer].sets |= 1u32 << idx;
                self.passes[consumer].waits |= 1u32 << idx;
                self.plans.push(BarrierPlan::default());
                pair.insert(idx);
                idx
            }
        };
        self.plans[idx].image_barriers.push(barrier);
        true
    }

    pub(super) fn emit_sets(&self, mut mask: u32, commands: &mut Vec<CompiledPassSubmit>) {
        while mask != 0 {
            let event_idx = mask.trailing_zeros();
            commands.push(CompiledPassSubmit::SetSplitEvent {
                name: "RdgSplitBarrierSet",
                event_idx,
                barriers: self.plans[event_idx as usize].clone(),
            });
            mask &= mask - 1;
        }
    }

    pub(super) fn emit_waits(&mut self, mut mask: u32, commands: &mut Vec<CompiledPassSubmit>) {
        while mask != 0 {
            let event_idx = mask.trailing_zeros();
            commands.push(CompiledPassSubmit::WaitSplitEvent {
                name: "RdgSplitBarrierWait",
                event_idx,
                barriers: std::mem::take(&mut self.plans[event_idx as usize]),
            });
            mask &= mask - 1;
        }
    }
}
