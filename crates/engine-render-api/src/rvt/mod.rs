//! Systematic UE6-modeled Runtime Virtual Texturing (RVT):
//! - `RvtWorld` ECS resource managing world-space RVT volumes, static/dynamic decals & stamps,
//!   world-space `RvtDirtyRect` invalidation, and `RequestPreload` hints (mirrors UE6
//!   `URuntimeVirtualTextureComponent` & `FRuntimeVirtualTextureSceneProxy`).
//! - `RuntimeVirtualTexture` CPU page table, `(frame << 4) + mip` child-before-parent LRU
//!   eviction, `DirtyPagesKeptMapped` in-place rebaking, and ancestor fallback propagation.
//! - Shared `GpuRvtStamp` (64 B), `GpuRvtVolume` (96 B), and `GpuRvtVolumeTable` (400 B) ABI
//!   matching `shaders/core/common.slang` and `shaders/core/rvt.slang`.

mod abi;
mod page_table;
#[cfg(test)]
mod tests;
mod world;

pub use abi::*;
pub use page_table::*;
pub use world::*;
