//! Core foundational primitives: generational `EntityId`, 128-bit `EntityTags`,
//! typed `AssetHandle<T>`, pre-allocated 64 KiB `WorldMemoryArena` block pool,
//! and bump-allocated `FrameArena`.

pub mod arena;
pub mod handles;
pub mod tags;

pub use arena::{
    BlockHeader, BlockId, CHUNK_BLOCK_ALIGN, CHUNK_BLOCK_BYTES, FrameArena, WorldMemoryArena,
};
pub use handles::{AssetHandle, AssetId, EntityId, Transform, UntypedAssetRef};
pub use tags::EntityTags;
