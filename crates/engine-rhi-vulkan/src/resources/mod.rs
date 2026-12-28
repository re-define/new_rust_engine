//! Vulkan resource primitives: device/transient buffers, images, bindless descriptor heap,
//! host-mapped staging ring, and timeline-gated deferred deletion queue.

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
