//! Core foundational primitives: generational `EntityId`, 128-bit `EntityTags`,
//! typed `AssetHandle<T>`, and pre-allocated 64 KiB `WorldMemoryArena` block pool.

pub mod arena;
pub mod handles;
pub mod motion;
pub mod system_graph;
pub mod tags;
pub mod time;

pub use arena::{BlockHeader, BlockId, CHUNK_BLOCK_ALIGN, CHUNK_BLOCK_BYTES, WorldMemoryArena};
pub use handles::{
    AssetHandle, AssetId, EntityId, FNV1A_64_OFFSET, Transform, UntypedAssetRef, fnv1a_64,
    fnv1a_64_extend,
};
pub use tags::{EntityTags, TagRegistry, tag_registry};
pub mod trace;
