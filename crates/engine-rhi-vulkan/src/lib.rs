//! Modern Vulkan 1.3 Render Hardware Interface built on `ash` + `gpu-allocator`.
//!
//! Core architectural pillars:
//! - Vulkan 1.3 Dynamic Rendering (`VK_KHR_dynamic_rendering`), Synchronization2,
//!   Timeline Semaphores, Buffer Device Address (BDA), and Bindless Descriptor Indexing.
//! - Lock-free `WorkerCommandPools` (`worker_slots × MAX_FRAMES_IN_FLIGHT`) enabling
//!   Task Workers to record Vulkan Secondary Command Buffers directly in parallel.
//! - Dedicated Transfer Queue + persistent-mapped `StagingRingBuffer` + `PageLease`.
//! - Dedicated `RhiThread` owning `vkQueueSubmit2`, `vkQueuePresentKHR`, and deferred deletion.

mod batch_pool;
pub mod commands;
pub mod device;
pub mod mega;
mod memory;
pub mod pipelines;
pub mod profiler;
pub mod resources;
pub mod rhi_thread;
pub mod swapchain;
mod validation;
pub use validation::{ResourceFrame, ResourceSite, ResourceValidation, ValidationStats};

pub use ash::vk;
pub use commands::{
    BarrierPlan, BufferBarrierDesc, CompiledPassSubmit, DynamicAttachmentDesc,
    DynamicRenderingPassDesc, ImageBarrierDesc, MAX_SPLIT_BARRIER_EVENTS, MemoryBarrierDesc,
    RhiFramePacket, RhiQueueKind, RhiSubmitBatch, SecondaryRecorder, StagingCopyCmd,
    StagingImageCopyCmd, StagingImageRegion, WorkerCommandPools,
};
pub use device::{ExtensionRequest, MAX_FRAMES_IN_FLIGHT, QueueFamilyIndices, VulkanDevice};
pub use gpu_allocator::MemoryLocation;
pub use memory::{
    DeviceMemoryBudget, GpuAllocationReport, GpuMemoryBlock, GpuMemoryChunk, GpuMemoryStats,
    MemoryClass, MemoryUsage,
};
pub use profiler::{
    GpuBatch, GpuFrame, GpuPass, GpuPassKind, GpuProfileMode, GpuProfiler, GpuQueue,
};
pub use resources::{
    BindlessHeap, DeferredDeletionQueue, DeletionStats, GpuBuffer, GpuImage, PageLease,
    StagingAllocation, StagingRingBuffer, TransientImage, TransientMemoryHeap, align_up_u64,
};
pub use rhi_thread::{RhiStats, RhiThread};
pub use swapchain::VulkanSwapchain;
