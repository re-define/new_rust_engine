//! Modern Vulkan 1.3 Render Hardware Interface implementing `engine-rhi` on `ash` + `gpu-allocator`.
//!
//! Core architectural pillars:
//! - Backend-agnostic public contract (`engine-rhi`): zero `ash::vk` or `gpu-allocator` re-exports!
//! - Vulkan 1.3 Dynamic Rendering (`VK_KHR_dynamic_rendering`), Synchronization2,
//!   Timeline Semaphores, Buffer Device Address (BDA), and Bindless Descriptor Indexing.
//! - Lock-free `WorkerCommandPools` (`worker_slots × MAX_FRAMES_IN_FLIGHT`) enabling
//!   Task Workers to record Secondary Command Buffers directly in parallel via `RenderEncoder`.
//! - Dedicated Transfer Queue + persistent-mapped `StagingRingBuffer` + `PageLease`.
//! - Dedicated `RhiThread` owning `vkQueueSubmit2`, `vkQueuePresentKHR`, and deferred deletion.

mod batch_pool;
pub mod commands;
pub(crate) mod convert;
pub mod device;
pub mod mega;
mod memory;
pub mod pipelines;
pub mod profiler;
pub mod ray_tracing;
pub mod resources;
pub mod rhi_thread;
pub mod swapchain;
mod validation;
pub mod vulkan_interop;

pub use convert::BarrierFoldStats;
pub use engine_rhi::*;
pub use ray_tracing::{KhrBlas, KhrBlasInput, KhrRayTracingDevice};
pub use validation::{ResourceFrame, ResourceSite, ResourceValidation, ValidationStats};

pub use commands::{
    CompiledPassSubmit, RhiFramePacket, RhiSubmitBatch, SecondaryRecorder, VulkanImmediateEncoder,
    WorkerCommandPools,
};
pub use device::{MAX_FRAMES_IN_FLIGHT, QueueFamilyIndices, VulkanDevice, VulkanRhiDevice};
pub use memory::{
    DeviceMemoryBudget, GpuAllocationReport, GpuMemoryBlock, GpuMemoryChunk, GpuMemoryStats,
    MemoryClass, MemoryUsage,
};
pub use profiler::{
    GpuBatch, GpuFrame, GpuPass, GpuPassKind, GpuProfileMode, GpuProfiler, GpuQueue,
};
pub use resources::{
    BindlessHeap, DeferredDeletionQueue, DeletionStats, GpuBuffer, GpuImage, PageLease,
    StagingAllocation, StagingRingBuffer, TransientBuffer, TransientImage, TransientMemoryHeap,
    align_up_u64,
};
pub use rhi_thread::{RhiStats, RhiThread, record_parallel_secondary_slice};
pub use swapchain::VulkanSwapchain;
