//! A single barrier list per producer/consumer pair. Sets and waits in the
//! output packet must carry identical barriers, even for a merged render pass.
use crate::{BarrierPlan, CompiledPassSubmit, ImageBarrierDesc, MAX_SPLIT_BARRIER_EVENTS};

const _: () = assert!(MAX_SPLIT_BARRIER_EVENTS <= u32::BITS as usize);

struct SplitEvent {
    producer: usize,
    consumer: usize,
    barriers: BarrierPlan,
}

/// A batch typically needs zero or one event. IDs are insertion positions
/// in this bounded list, even when a full list receives another barrier.
#[derive(Default)]
pub(super) struct SplitEvents {
    events: Vec<SplitEvent>,
}

impl SplitEvents {
    pub(super) fn len(&self) -> usize {
        self.events.len()
    }

    pub(super) fn masks(&self) -> impl Iterator<Item = (usize, usize, u32)> {
        self.events
            .iter()
            .enumerate()
            .map(|(idx, event)| (event.producer, event.consumer, 1u32 << idx))
    }

    pub(super) fn try_add(
        &mut self,
        producer: usize,
        consumer: usize,
        barrier: ImageBarrierDesc,
    ) -> bool {
        let idx = self
            .events
            .iter()
            .position(|e| e.producer == producer && e.consumer == consumer)
            .unwrap_or(self.events.len());
        if idx == MAX_SPLIT_BARRIER_EVENTS {
            return false;
        }
        if idx == self.events.len() {
            self.events.push(SplitEvent {
                producer,
                consumer,
                barriers: BarrierPlan::default(),
            });
        }
        self.events[idx].barriers.image_barriers.push(barrier);
        true
    }

    pub(super) fn emit_sets(&self, mut mask: u32, commands: &mut Vec<CompiledPassSubmit>) {
        while mask != 0 {
            let event_idx = mask.trailing_zeros();
            commands.push(CompiledPassSubmit::SetSplitEvent {
                name: "RdgSplitBarrierSet",
                event_idx,
                barriers: self.events[event_idx as usize].barriers.clone(),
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
                barriers: std::mem::take(&mut self.events[event_idx as usize].barriers),
            });
            mask &= mask - 1;
        }
    }
}
