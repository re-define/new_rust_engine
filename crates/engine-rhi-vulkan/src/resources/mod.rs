//! Vulkan resource primitives: device/transient buffers, images, bindless descriptor heap,
//! host-mapped staging ring, and timeline-gated deferred deletion queue.

use crate::memory::DeviceAllocation;
use std::sync::Arc;

mod bindless;
mod buffer;
mod deletion;
mod images;
mod staging;

pub use bindless::BindlessHeap;
pub use buffer::{GpuBuffer, TransientBuffer};
pub use deletion::{DeferredDeletionQueue, DeletionStats};
pub use images::{GpuImage, TransientImage, TransientMemoryHeap};
pub use staging::{StagingAllocation, StagingRingBuffer};

/// Shared heaps outlive all aliased resources. Dedicated allocations belong to just one.
enum ResourceMemory {
    Owned(DeviceAllocation),
    Shared(Arc<TransientMemoryHeap>),
}

impl ResourceMemory {
    fn allocation(&self) -> &DeviceAllocation {
        match self {
            Self::Owned(allocation) => allocation,
            Self::Shared(heap) => &heap.allocation,
        }
    }
}
